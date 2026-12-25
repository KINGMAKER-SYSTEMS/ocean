//! Room attachments: the doc, the spec, the screenshot a room needs everybody
//! to be looking at.
//!
//! `ocean-store` indexes attachments (`room_attachments`, one row per file);
//! this module owns everything about the BYTES — where they live, how big they
//! are allowed to be, what id they are filed under, and how they are served
//! back. The split is deliberate and matches the rest of the daemon: SQL lives
//! in `ocean-store`, HTTP and filesystem live here.
//!
//! Four handlers, one durable directory tree:
//!
//! ```text
//! POST   /v1/rooms/persistent/{key}/attachments        upload
//! GET    /v1/rooms/persistent/{key}/attachments        list (metadata only)
//! GET    /v1/rooms/persistent/{key}/attachments/{id}   download
//! DELETE /v1/rooms/persistent/{key}/attachments/{id}   remove row + bytes
//! ```
//!
//! Three rules run through all of it, and none of them is negotiable:
//!
//! 1. **No caller-supplied string ever becomes a path component.** Not the
//!    filename, not the attachment id, and — the one the brief did not name —
//!    not the room key. `RoomKey::new` performs zero validation
//!    (`ocean-core/src/lib.rs`: it is literally `Self(value.into())`), keys in
//!    the wild already look like `call:xyz`, and nothing stops `../../..`, a
//!    4 KB key, or two keys that APFS case-folds onto one directory. The room
//!    directory is therefore `sha256(key)` in hex — always derived at use, never
//!    stored — which removes traversal, length, and case-folding collisions in
//!    one move. The attachment id is server-minted AND re-validated as
//!    `[0-9a-f]{32}` before every filesystem call, because "it was safe when we
//!    minted it" is not a property the URL parser preserves.
//! 2. **The DECLARED content type is recorded and never acted on.** The daemon
//!    serves browser origins (loopback, the Ocean extension,
//!    `tauri://localhost`), so echoing an uploader-declared `text/html` back on
//!    a download is stored XSS against ocean-surface. What a download serves is
//!    therefore either `application/octet-stream` or a type DERIVED FROM THE
//!    BYTES by [`sniff_image_content_type`] — never the uploader's string. The
//!    derivation is a CLOSED allowlist of non-scriptable raster image
//!    signatures (PNG, JPEG, GIF, WebP, and deliberately never SVG), so the
//!    worst a mis-derivation can claim is that some bytes are a PNG, and
//!    `X-Content-Type-Options: nosniff` stays on in EVERY branch precisely so
//!    the browser cannot then re-interpret those bytes as anything else.
//!    `Content-Disposition: attachment` also stays on in every branch: a
//!    browser renders an `<img src>` subresource regardless of it, which is all
//!    an inline-media surface needs, so there is no reason to also surrender
//!    the top-level-navigation defence to buy something already in hand. "Every
//!    branch" includes every FILENAME, which is why [`content_disposition`]
//!    encodes the name rather than formatting it: a filename is UTF-8 and a
//!    header parameter is not, and the naive version dropped the entire header
//!    on the names it could not spell — losing the defence to say nothing about
//!    a name.
//! 3. **Bytes are written and fsynced BEFORE the row commits.** The two writes
//!    cannot be one transaction — one is SQLite, one is the filesystem — so the
//!    order is chosen by which residue is survivable. An orphan blob is
//!    unreferenced garbage the upload path immediately unlinks (and a crash
//!    leaves it for a future GC sweep). An orphan row is a download that 500s
//!    forever.
//!
//! This module owns durable upload/list/download/delete only. Prompt assembly,
//! maintenance and context selection are separate dependent stages. Unix storage
//! uses descriptor-relative no-follow operations; unsupported platforms fail closed.

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use ocean_core::{RoomKey, RoomParticipantKind};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistent_rooms::{
    invalid_request_response, publish_room_wake, room_store_error_response,
};
use crate::AppState;

/// Hard ceiling on one attachment. A room context file is a spec, a screenshot,
/// or a PDF; 8 MiB covers those with room to spare and keeps a single upload
/// from parking that much of the daemon's heap per concurrent request.
///
/// This is enforced twice, on purpose: `DefaultBodyLimit` at the route refuses
/// anything far over it without buffering, and the handler refuses anything over
/// it with a typed `attachment_too_large` body. See [`BODY_LIMIT_SLACK`].
pub(super) const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;

/// How far above [`MAX_ATTACHMENT_BYTES`] the route's body limit sits.
///
/// axum-core imposes a 2 MiB default body limit, so WITHOUT an explicit
/// `DefaultBodyLimit` layer an 8 MiB cap would be fiction and every upload past
/// 2 MiB would die with an untyped 413 that looks like our bug. With the layer
/// set to cap + slack, a body a little over the cap still reaches the handler
/// and gets the typed JSON rejection that tells the client what the limit is,
/// while a gigabyte body is refused by the layer and never buffered at all.
pub(super) const BODY_LIMIT_SLACK: usize = 4096;

/// Longest declared content type we will record. Long enough for any real MIME
/// type with parameters, short enough that the column is not a free text field.
const MAX_CONTENT_TYPE_LEN: usize = 128;

/// Longest filename we will record. Display only — see [`sanitize_filename`].
const MAX_FILENAME_LEN: usize = 128;

// ---- Path derivation --------------------------------------------------------

/// Root of the attachment blob tree.
///
/// It sits next to the `rooms.db` that indexes it, so `OCEAN_DB_PATH` moves the
/// metadata and the bytes together instead of splitting a room's file across two
/// unrelated locations. Resolved ONCE at startup and carried on
/// [`AppState::room_attachments_root`] rather than re-read from the environment
/// per request — the same TASK-58 rule the runtime config dir already follows,
/// so parallel tests can inject a tempdir instead of racing on process env.
pub(super) fn room_attachments_root() -> std::path::PathBuf {
    ocean_store::places::room_attachments(&ocean_agent::config_dir_from_env())
}

/// Where one room's blobs live: `<root>/<hex sha256 of the room key>`.
///
/// The hash is the whole traversal defence. A room key is an unvalidated
/// free-form string, so joining it raw would let `../../..` (or a key long
/// enough to blow the filesystem's name limit, or two keys APFS folds together)
/// escape or collide. Hashing is one-way and fixed-width, so the derived
/// directory is always exactly 64 hex characters and always inside the root.
/// Never stored: it is recomputed on every use, so there is no persisted path to
/// go stale or be tampered with.
///
/// `pub(super)` for exactly one caller beyond this module: `room_maintenance`'s
/// orphan sweep, which has to derive the expected directory of every room the
/// store knows in order to tell whose the tree's directories are. Because the
/// hash is one-way and never stored, that derivation is the ONLY way to ask the
/// question at all — and it must be THIS derivation. A sweep that hashed room
/// keys itself would be a second implementation of the traversal defence, and
/// the failure mode of the two disagreeing is not a missed orphan: it is the
/// sweep deleting every live room's files as unrecognised.
pub(super) fn room_dir(root: &std::path::Path, key: &RoomKey) -> std::path::PathBuf {
    let mut digest = Sha256::new();
    digest.update(key.as_str().as_bytes());
    root.join(format!("{:x}", digest.finalize()))
}

/// Is this a well-formed attachment id? Exactly 32 lowercase hex characters.
///
/// Ids are server-minted, so in practice this cannot fail — which is exactly why
/// it is re-checked before every filesystem call. The value arriving at
/// [`room_download_attachment`] came off the URL, and the only thing standing
/// between "we minted safe ids" and "someone typed `../../rooms.db`" is a
/// validator that runs on the value actually in hand.
fn is_attachment_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The blob path for one attachment, or `None` if the id is not well-formed.
///
/// Returning `Option` rather than building a path and hoping keeps the check on
/// the only route to the filesystem: there is no way to obtain a path for a
/// malformed id.
pub(super) fn blob_path(
    root: &std::path::Path,
    key: &RoomKey,
    id: &str,
) -> Option<std::path::PathBuf> {
    is_attachment_id(id).then(|| room_dir(root, key).join(id))
}

/// A fresh attachment id. v4 UUID, hyphens stripped: 32 lowercase hex chars, so
/// it satisfies [`is_attachment_id`] by construction.
fn mint_attachment_id() -> String {
    Uuid::new_v4().simple().to_string()
}

/// Reduce an uploader-supplied filename to something safe to store and to echo
/// in a `Content-Disposition` header.
///
/// This is cheap on purpose. The filename is DISPLAY ONLY — it never becomes a
/// path component (the blob is filed under the attachment id), so this does not
/// need to be a hardened path sanitizer, and nobody should later "improve" it
/// into one. What it does need to guarantee is that the value cannot inject a
/// header or a transcript line: control characters are stripped, any directory
/// prefix a browser tacked on is dropped, `.`/`..` are refused outright, and the
/// result is bounded.
fn sanitize_filename(raw: &str) -> Option<String> {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(MAX_FILENAME_LEN)
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return None;
    }
    Some(cleaned)
}

/// The download's `Content-Disposition`, for any filename a row can hold.
///
/// [`sanitize_filename`] deliberately keeps non-ASCII characters — `café.png`
/// is the name the uploader gave the file and the name the room should show —
/// and formatting one straight into the parameter fails in two directions at
/// once, so this owns both.
///
/// The first is a WRONG NAME. `HeaderValue` accepts `0x80..=0xff` (RFC 9110
/// `obs-text`), so raw UTF-8 does reach the wire — but RFC 6266's `filename` is
/// a bare quoted-string with no charset, and clients guess differently:
/// Firefox and Chrome read those bytes as Latin-1 and save `cafÃ©.png`. So the
/// name is carried twice, the way RFC 6266 §4.3 says to — an ASCII skeleton in
/// `filename=` for clients that only parse that, and an RFC 5987
/// `filename*=UTF-8''…` that says what the bytes actually mean. Skeleton, not
/// transliteration: every non-graphic char becomes `_`, so `café.png` is
/// `caf_.png` and `日本語.png` is `___.png`. There is no folding table here.
///
/// The second is a MISSING HEADER. `from_str` does refuse `0x00..=0x1f` and
/// `0x7f`, and the caller used to drop the whole header when it did, rather
/// than fall back to the id as its comment claimed — an outcome the module
/// header's rule 2 cannot afford, since the derived `Content-Type` rests on
/// `attachment` being unconditional. Every byte this builds is visible ASCII,
/// so the value cannot fail and the header is PRESENT in every branch.
fn content_disposition(filename: &str, id: &str) -> HeaderValue {
    // Space is legal inside a quoted-string and common in real filenames; `"`
    // and `\` are the two that would end or escape it.
    let ascii: String = filename
        .chars()
        .map(|c| match c {
            '"' | '\\' => '_',
            c if c == ' ' || c.is_ascii_graphic() => c,
            _ => '_',
        })
        .collect();
    let ascii = ascii.trim();
    if ascii.is_empty() {
        // Only a row `sanitize_filename` never saw can land here. Fall back to
        // the id, which is `[0-9a-f]{32}` by construction and so can never fail
        // the way the name it replaces did.
        return HeaderValue::from_str(&format!("attachment; filename=\"{id}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    }

    if ascii == filename {
        // Nothing was lost, so `filename*` would only repeat what is already
        // there — and a second parameter is a second thing a client can
        // disagree with us about.
        return HeaderValue::from_str(&format!("attachment; filename=\"{ascii}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    }

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(filename.len());
    for b in filename.bytes() {
        // RFC 5987 `attr-char`. Everything else — `%` itself included — is
        // escaped, so the value cannot grow a `;` or a `"` of its own.
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[usize::from(b >> 4)] as char);
            encoded.push(HEX[usize::from(b & 0x0f)] as char);
        }
    }

    HeaderValue::from_str(&format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}"
    ))
    // Unreachable: every byte above is visible ASCII. A bare `attachment` still
    // refuses the top-level render, which is the property rule 2 depends on.
    .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// Is the DECLARED content type storable? Bounded, non-empty, visible ASCII.
///
/// This validates shape, not meaning: nothing downstream trusts the value, so
/// there is no allowlist of real MIME types to check against. The bound exists
/// so the column cannot become an arbitrary-length client-controlled blob, and
/// the visible-ASCII rule so the recorded string can never carry a newline into
/// a log line or a rendered view.
fn is_storable_content_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CONTENT_TYPE_LEN
        && value.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// The content type DERIVED from an attachment's leading bytes, or `None` when
/// nothing on the allowlist matches.
///
/// This is the counterpart to [`is_storable_content_type`], and the split
/// between them is the whole rule: the DECLARATION is shape-checked, stored, and
/// never served, while this — computed from bytes the row already vouches for —
/// is the only thing that ever reaches a `Content-Type` header.
///
/// The allowlist is CLOSED and holds only raster formats, which have no script
/// surface for a browser to execute. SVG is absent on purpose and must stay
/// absent: it is XML that can carry `<script>`, and it has no magic bytes to
/// recognise it by in the first place, so admitting it would mean trusting
/// either the declaration or a content heuristic — the two things this module
/// refuses to do. Anything unrecognised falls back to `application/octet-stream`
/// at the call site rather than being guessed at.
///
/// Every comparison is a `starts_with` or a bounds-checked window, so a file
/// shorter than a signature matches nothing instead of panicking.
fn sniff_image_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    // WebP is the one signature that is not a prefix: `RIFF`, then a four-byte
    // chunk length carrying no format information, then `WEBP`. Matching on
    // `RIFF` alone would claim every AVI and WAV file as an image, so the
    // eight-byte gap has to be stepped over rather than ignored.
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

// ---- Wire types -------------------------------------------------------------

/// Upload metadata, carried in the QUERY STRING rather than custom headers.
///
/// This is not a style choice. `cors.rs` allows exactly `content-type` and
/// `authorization` on cross-origin requests, so any `X-Ocean-Attachment-*`
/// header would work under curl and fail the browser preflight — breaking
/// ocean-surface uploads in a way no Rust test would catch. The body is
/// therefore raw bytes with its `Content-Type` header ignored entirely, and
/// every piece of metadata travels in the URL.
#[derive(Debug, Deserialize)]
pub(super) struct UploadAttachmentQuery {
    /// What to call the file in the room. Display only.
    filename: String,
    /// The uploader's DECLARED content type. Recorded, never trusted.
    content_type: String,
    /// Participant id of the uploader. Roster-checked inside the store
    /// transaction; caller-asserted, exactly like `author_id` on the artifact
    /// routes.
    uploader_id: String,
}

/// Who is removing an attachment.
///
/// A query parameter rather than a request body because DELETE-with-body is
/// unreliable from browsers and proxies, and both the roster check and the
/// transcript marker need an identity to name.
#[derive(Debug, Deserialize)]
pub(super) struct DeleteAttachmentQuery {
    actor_id: String,
}

// ---- Shared gates -----------------------------------------------------------

/// Refuse a write that claims an Agent's or System's identity.
///
/// Ported from `room_create_artifact`'s Finding-B check, which is a
/// mutation-tested rule: `uploader_id` is caller-supplied and only
/// roster-checked, so without this a hostile local caller could attach a file AS
/// somebody's agent, or as the daemon's own `system` author. An agent's work
/// product comes from the daemon's convene path, never from a client claiming
/// its identity over the wire. Returns the ready-made 403 when the claim is
/// forged, `None` when it is fine (including for an id that is not on the roster
/// at all — that is the store's refusal to make, inside its transaction).
fn forged_author_response(
    state: &AppState,
    key: &RoomKey,
    claimed: &str,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let claimed_kind = state
        .rooms
        .read(|store| store.load_room(key, false))
        .ok()
        .flatten()
        .and_then(|room| {
            room.participants
                .iter()
                .find(|p| p.id == claimed)
                .map(|p| p.kind)
        });
    matches!(
        claimed_kind,
        Some(RoomParticipantKind::Agent) | Some(RoomParticipantKind::System)
    )
    .then(|| {
        (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "forged_attachment_author",
                "error": "an agent's attachment is written by the daemon, not by a client claiming its identity",
            })),
        )
    })
}

/// The 400 for an attachment id that is not `[0-9a-f]{32}`.
///
/// Its own code (rather than the generic `invalid_request`) because this is the
/// traversal rejection, and an operator reading a log wants to see that
/// distinctly from an ordinary malformed body.
fn malformed_attachment_id_response() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "ok": false,
            "code": "malformed_attachment_id",
            "error": "an attachment id is exactly 32 lowercase hex characters",
        })),
    )
}

// ---- Handlers ---------------------------------------------------------------

/// `POST /v1/rooms/persistent/{key}/attachments` — put a file in the room.
///
/// The body is raw bytes (the `voice_stt` precedent), so an 8 MiB file costs
/// 8 MiB rather than base64's 11. Ordering is load-bearing: everything cheap and
/// refusable happens before a single byte is written, the blob is durable before
/// the row commits, and a store failure unlinks what was just written.
pub(super) async fn room_upload_attachment(
    State(state): State<AppState>,
    Path(key): Path<String>,
    Query(query): Query<UploadAttachmentQuery>,
    body: Bytes,
) -> (StatusCode, Json<serde_json::Value>) {
    let key = RoomKey::new(key.trim());
    if key.as_str().is_empty() {
        return invalid_request_response();
    }
    let Some(filename) = sanitize_filename(&query.filename) else {
        return invalid_request_response();
    };
    let content_type = query.content_type.trim();
    if !is_storable_content_type(content_type) {
        return invalid_request_response();
    }
    let uploader = query.uploader_id.trim();
    if uploader.is_empty() {
        return invalid_request_response();
    }
    // An empty attachment is a client bug every time: there is no room context
    // in zero bytes, and admitting it costs a row, a blob, and a transcript line
    // that all say nothing.
    if body.is_empty() {
        return invalid_request_response();
    }
    if body.len() > MAX_ATTACHMENT_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "ok": false,
                "code": "attachment_too_large",
                "error": format!(
                    "attachment is {} bytes; the limit is {MAX_ATTACHMENT_BYTES}",
                    body.len()
                ),
                "max_bytes": MAX_ATTACHMENT_BYTES,
            })),
        );
    }
    // Cheap pre-check so an unknown room is a friendly 404 before we touch the
    // filesystem. It is NOT the authority — the store re-checks room-open and
    // roster inside its own transaction, so a room closing mid-upload still
    // fails correctly and leaves nothing but a blob we unlink below.
    let room_known = state
        .rooms
        .read(|store| store.is_open(&key))
        .unwrap_or(false);
    if !room_known {
        return super::persistent_rooms::room_not_open((
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "unknown_room",
                "error": format!("no open room with key '{key}'"),
            })),
        ));
    }
    if let Some(refusal) = forged_author_response(&state, &key, uploader) {
        return refusal;
    }

    let _publication = publication_guard();
    let id = mint_attachment_id();
    let sha256 = format!("{:x}", Sha256::digest(&body));
    let byte_len = body.len() as u64;
    let root = state.room_attachments_root.as_path();
    let dir = room_dir(root, &key);
    let Some(path) = blob_path(root, &key, &id) else {
        // Unreachable: `mint_attachment_id` produces 32 hex chars. If it ever
        // stops doing so, refusing is far better than writing to a path we did
        // not validate.
        return internal_error("minted attachment id failed its own validation");
    };
    let custody = match write_blob(&dir, &path, &body) {
        Ok(custody) => custody,
        Err(e) => {
            tracing::warn!(room = %key, error = %e, "room attachment blob write failed");
            return internal_error("could not store the attachment bytes");
        }
    };

    let result = state.rooms.write(|store| {
        store.add_human_attachment(
            &key,
            &id,
            &filename,
            content_type,
            byte_len,
            &sha256,
            uploader,
            Utc::now(),
        )
    });
    match result {
        Ok((attachment, message)) => {
            // The marker is live on the room's SSE tail, so every client learns
            // the file exists without polling.
            publish_room_wake(&state, &key, &message);
            (
                StatusCode::CREATED,
                Json(json!({ "ok": true, "attachment": attachment })),
            )
        }
        Err(e) => {
            // The row did not commit, so nothing references these bytes. Best
            // effort: a failed unlink leaves unreachable garbage, which is the
            // survivable half of this trade.
            let _ = custody.remove(&id);
            room_store_error_response(e)
        }
    }
}

/// `GET /v1/rooms/persistent/{key}/attachments` — what is in this room.
///
/// Metadata only; the bytes are one more request away. A soft-closed room is
/// served as an audit read, like `/transcript` and `/snapshot`, and says so with
/// `closed: true`; a room that never existed gets the one DoD 1.10 not-open
/// answer instead of the empty list it used to (which read as "an open room
/// with nothing in it").
pub(super) async fn room_list_attachments(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    let key = RoomKey::new(key.trim());
    let listed = state.rooms.read(|store| {
        // Existence probes, not `get`: no record hydration to answer a flag.
        if !store.room_exists_including_closed(&key)? {
            return Err(ocean_store::RoomStoreError::UnknownRoom(key.clone()));
        }
        let closed = !store.is_open(&key)?;
        Ok((store.attachments(&key)?, closed))
    });
    match listed {
        Ok((attachments, closed)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "attachments": attachments, "closed": closed })),
        ),
        Err(e) => room_store_error_response(e),
    }
}

/// `GET /v1/rooms/persistent/{key}/attachments/{attachment_id}` — the bytes.
///
/// Never the declared type. What goes on the wire is either
/// `application/octet-stream` or an image type [`sniff_image_content_type`]
/// derived from the bytes themselves. See the module header: the daemon answers
/// browser origins, so reflecting an uploader-chosen `text/html` here is stored
/// XSS against ocean-surface.
///
/// `nosniff` and `Content-Disposition: attachment` are unconditional in BOTH
/// branches, and that is what keeps a derived type from being an escalation: a
/// browser told `image/png` with `nosniff` will not render the body as anything
/// but an image, whatever the bytes turn out to be. `attachment` stays because
/// an `<img src>` subresource renders regardless of it — the inline case this
/// derivation exists for is already paid for by the type alone. Unconditional
/// means for every filename too: [`content_disposition`] owns the encoding so
/// that a name a header cannot spell verbatim costs the name's spelling, never
/// the header.
///
/// The row is the authority and the disk is a cache, so the stored bytes are
/// re-checked against the row's length and hash on every read. That is O(n) with
/// n bounded by the 8 MiB cap, and it turns a truncated, swapped, or
/// half-written file into an honest 500 instead of a silently wrong download.
pub(super) async fn room_download_attachment(
    State(state): State<AppState>,
    Path((key, attachment_id)): Path<(String, String)>,
) -> Response {
    let key = RoomKey::new(key.trim());
    let id = attachment_id.trim();
    // Shape first, BEFORE any filesystem access — a malformed id never reaches
    // a path-building call at all.
    let Some(path) = blob_path(state.room_attachments_root.as_path(), &key, id) else {
        return malformed_attachment_id_response().into_response();
    };
    let row = match state.rooms.read(|store| store.attachment(&key, id)) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "ok": false,
                    "code": "unknown_attachment",
                    "error": format!("room '{key}' has no attachment '{id}'"),
                })),
            )
                .into_response()
        }
        Err(e) => return room_store_error_response(e).into_response(),
    };

    let Some(bytes) = read_verified_blob(&path, &key, &row) else {
        return bytes_missing_response(&key, id);
    };

    // Derived from the bytes just verified against the row — never from
    // `row.content_type`, which is only the uploader's word for it.
    let served_type = sniff_image_content_type(&bytes).unwrap_or("application/octet-stream");

    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(served_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Unconditional, and `content_disposition` is what makes it so: a filename
    // is UTF-8 and a header is not, so the encoding has to be its job rather
    // than a `format!` that can quietly fail.
    headers.insert(
        header::CONTENT_DISPOSITION,
        content_disposition(&row.filename, id),
    );
    response
}

/// `DELETE /v1/rooms/persistent/{key}/attachments/{attachment_id}` — take it
/// back out.
///
/// Row first, bytes second, and only after the commit: the row is what makes a
/// blob reachable, so removing it first means a crash between the two leaves an
/// unreferenced file rather than a live row pointing at nothing.
pub(super) async fn room_delete_attachment(
    State(state): State<AppState>,
    Path((key, attachment_id)): Path<(String, String)>,
    Query(query): Query<DeleteAttachmentQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    let key = RoomKey::new(key.trim());
    let id = attachment_id.trim();
    let Some(path) = blob_path(state.room_attachments_root.as_path(), &key, id) else {
        return malformed_attachment_id_response();
    };
    let actor = query.actor_id.trim();
    if actor.is_empty() {
        return invalid_request_response();
    }
    // Same gate as the upload: a client must not delete a room's file while
    // claiming to be one of its agents or the daemon itself.
    if let Some(refusal) = forged_author_response(&state, &key, actor) {
        return refusal;
    }
    // Capture the directory before SQL; postcommit cleanup never re-resolves it.
    let custody = match BlobDir::open(path.parent().expect("derived room directory"), false) {
        Ok(dir) => Some(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return internal_error("could not safely access attachment storage"),
    };
    let result = state
        .rooms
        .write(|store| store.remove_human_attachment(&key, id, actor, Utc::now()));
    match result {
        Ok((removed, message)) => {
            // Best effort, post-commit. A failed unlink leaves an unreachable
            // file; a pre-commit unlink would risk deleting bytes for a row that
            // then failed to be removed.
            if let Some(dir) = custody {
                let _ = dir.remove(id);
            }
            publish_room_wake(&state, &key, &message);
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "removed": removed })),
            )
        }
        Err(e) => room_store_error_response(e),
    }
}

// ---- Internals --------------------------------------------------------------

/// Directory capability: all blob names are resolved relative to this descriptor.
/// The configured parent is trusted; attachment root/room components never follow links.
#[cfg(unix)]
pub(super) struct BlobDir(std::fs::File);

#[cfg(unix)]
impl BlobDir {
    fn name(name: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
        use std::os::unix::ffi::OsStrExt;
        if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
            return Err(std::io::Error::other("invalid blob component"));
        }
        std::ffi::CString::new(name.as_bytes()).map_err(std::io::Error::other)
    }

    fn open_at(
        parent: &std::fs::File,
        name: &std::ffi::CStr,
        flags: i32,
        mode: u32,
    ) -> std::io::Result<std::fs::File> {
        use std::os::fd::{AsRawFd, FromRawFd};
        // SAFETY: parent owns a live fd, name is NUL terminated, and returned fd
        // is transferred exactly once to File. No-follow applies to every child.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }

    fn child(
        parent: &std::fs::File,
        name: &std::ffi::OsStr,
        create: bool,
    ) -> std::io::Result<std::fs::File> {
        use std::os::fd::AsRawFd;
        let name = Self::name(name)?;
        if create {
            let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
            if result < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        let dir = Self::open_at(parent, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        if create {
            use std::os::unix::fs::PermissionsExt;
            dir.set_permissions(std::fs::Permissions::from_mode(0o700))?;
            dir.sync_all()?;
            parent.sync_all()?;
        }
        Ok(dir)
    }

    fn storage_parent(root: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        let parent = root
            .parent()
            .ok_or_else(|| std::io::Error::other("missing storage parent"))?;
        if parent.as_os_str().is_empty() {
            std::path::Path::new(".").canonicalize()
        } else {
            parent.canonicalize()
        }
    }

    pub(super) fn open(room_dir: &std::path::Path, create: bool) -> std::io::Result<Self> {
        let root = room_dir
            .parent()
            .ok_or_else(|| std::io::Error::other("missing attachment root"))?;
        let parent = Self::open_root(root, create)?;
        Ok(Self(Self::child(
            &parent.0,
            room_dir
                .file_name()
                .ok_or_else(|| std::io::Error::other("missing room name"))?,
            create,
        )?))
    }

    pub(super) fn open_root(root: &std::path::Path, create: bool) -> std::io::Result<Self> {
        let parent = Self::storage_parent(root)?;
        let mut descriptor = std::fs::File::open("/")?;
        for component in parent.components() {
            if let std::path::Component::Normal(name) = component {
                descriptor = Self::child(&descriptor, name, false)?;
            }
        }
        Ok(Self(Self::child(
            &descriptor,
            root.file_name()
                .ok_or_else(|| std::io::Error::other("missing root name"))?,
            create,
        )?))
    }

    pub(super) fn open_child(&self, name: &std::ffi::OsStr) -> std::io::Result<Self> {
        Ok(Self(Self::child(&self.0, name, false)?))
    }

    pub(super) fn metadata(&self) -> std::io::Result<std::fs::Metadata> {
        self.0.metadata()
    }

    pub(super) fn matches_metadata(&self, expected: &std::fs::Metadata) -> std::io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let current = self.metadata()?;
        Ok(current.dev() == expected.dev() && current.ino() == expected.ino())
    }

    pub(super) fn entry_metadata(
        &self,
        name: &std::ffi::OsStr,
    ) -> std::io::Result<std::fs::Metadata> {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let name = Self::name(name)?;
        let mut prior = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                prior.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let prior = unsafe { prior.assume_init() };
        let kind = prior.st_mode & libc::S_IFMT;
        if kind != libc::S_IFREG && kind != libc::S_IFDIR {
            return Err(std::io::Error::other("unsupported attachment entry"));
        }
        let file = Self::open_at(
            &self.0,
            &name,
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
            0,
        )?;
        let metadata = file.metadata()?;
        #[allow(clippy::unnecessary_cast)] // macOS has an i32 here
        let prior_dev = prior.st_dev as u64;
        if metadata.dev() != prior_dev || metadata.ino() != prior.st_ino {
            return Err(std::io::Error::other("attachment entry changed"));
        }
        Ok(metadata)
    }

    pub(super) fn remove_measured(
        &self,
        name: &std::ffi::OsStr,
        expected: &std::fs::Metadata,
    ) -> std::io::Result<(u64, bool)> {
        use std::os::unix::fs::MetadataExt;
        let current = self.entry_metadata(name)?;
        if !current.is_file()
            || current.dev() != expected.dev()
            || current.ino() != expected.ino()
            || current.len() != expected.len()
            || current.modified()? != expected.modified()?
        {
            return Err(std::io::Error::other("attachment entry changed"));
        }
        self.unlink(&Self::name(name)?)?;
        // The unlink succeeded even if the durability barrier fails; accounting
        // describes removed bytes. A later GC can safely repeat after a crash.
        Ok((current.len(), self.0.sync_all().is_ok()))
    }

    pub(super) fn remove_empty_child(
        &self,
        name: &std::ffi::OsStr,
        expected: &Self,
    ) -> std::io::Result<bool> {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let current = self.entry_metadata(name)?;
        let expected = expected.metadata()?;
        if !current.is_dir() || current.dev() != expected.dev() || current.ino() != expected.ino() {
            return Err(std::io::Error::other("attachment directory changed"));
        }
        let name = Self::name(name)?;
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(self.0.sync_all().is_ok())
    }

    pub(super) fn names(&self) -> std::io::Result<BlobNames> {
        use std::os::fd::IntoRawFd;
        // Separate open description, so enumerating again does not inherit a
        // previous stream's offset; the literal dot cannot escape this handle.
        let name = std::ffi::CString::new(".").expect("literal");
        let fd =
            Self::open_at(&self.0, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?.into_raw_fd();
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = std::io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            return Err(error);
        }
        Ok(BlobNames(stream))
    }

    fn unlink(&self, name: &std::ffi::CStr) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn remove(&self, id: &str) -> std::io::Result<()> {
        if !is_attachment_id(id) {
            return Err(std::io::Error::other("invalid attachment id"));
        }
        self.unlink(&Self::name(id.as_ref())?)?;
        self.0.sync_all()
    }

    fn write(&self, id: &str, body: &[u8]) -> std::io::Result<()> {
        use std::{io::Write, os::fd::AsRawFd};
        if !is_attachment_id(id) || body.len() > MAX_ATTACHMENT_BYTES {
            return Err(std::io::Error::other("invalid attachment blob"));
        }
        let name = Self::name(id.as_ref())?;
        let temp = Self::name(format!(".{}.tmp", mint_attachment_id()).as_ref())?;
        let mut file = Self::open_at(
            &self.0,
            &temp,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        let mut published = false;
        let result = (|| {
            file.write_all(body)?;
            file.sync_all()?;
            // linkat publishes atomically without overwriting a colliding id.
            if unsafe {
                libc::linkat(
                    self.0.as_raw_fd(),
                    temp.as_ptr(),
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    0,
                )
            } < 0
            {
                return Err(std::io::Error::last_os_error());
            }
            published = true;
            self.unlink(&temp)?;
            self.0.sync_all()
        })();
        if result.is_err() {
            let _ = self.unlink(&temp);
            if published {
                let _ = self.unlink(&name);
            }
            let _ = self.0.sync_all();
        }
        result
    }

    fn read(&self, id: &str, expected: u64) -> std::io::Result<Vec<u8>> {
        use std::{io::Read, os::fd::AsRawFd, os::unix::fs::MetadataExt};
        if !is_attachment_id(id) || expected > MAX_ATTACHMENT_BYTES as u64 {
            return Err(std::io::Error::other("invalid attachment blob"));
        }
        let name = Self::name(id.as_ref())?;
        let mut prior = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                prior.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let prior = unsafe { prior.assume_init() };
        if prior.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(std::io::Error::other("attachment is not a regular file"));
        }
        // NONBLOCK also closes a regular-file-to-FIFO swap between stat/open.
        let file = Self::open_at(
            &self.0,
            &name,
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
            0,
        )?;
        let metadata = file.metadata()?;
        #[allow(clippy::unnecessary_cast)] // macOS has an i32 here
        let prior_dev = prior.st_dev as u64;
        if !metadata.is_file()
            || metadata.len() != expected
            || metadata.dev() != prior_dev
            || metadata.ino() != prior.st_ino
        {
            return Err(std::io::Error::other("attachment file changed"));
        }
        let mut bytes = Vec::new();
        (&file).take(expected + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != expected || file.metadata()?.len() != expected {
            return Err(std::io::Error::other("attachment length changed"));
        }
        Ok(bytes)
    }
}

#[cfg(unix)]
pub(super) struct BlobNames(*mut libc::DIR);
#[cfg(unix)]
impl BlobNames {
    fn finish(
        &mut self,
        error: Option<std::io::Error>,
    ) -> Option<std::io::Result<std::ffi::OsString>> {
        if !self.0.is_null() {
            unsafe {
                libc::closedir(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
        error.map(Err)
    }
}
#[cfg(unix)]
impl Drop for BlobNames {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
}
#[cfg(unix)]
impl Iterator for BlobNames {
    type Item = std::io::Result<std::ffi::OsString>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_null() {
            return None;
        }
        use std::os::unix::ffi::OsStringExt;
        loop {
            #[cfg(target_os = "macos")]
            let errno = unsafe { libc::__error() };
            #[cfg(target_os = "linux")]
            let errno = unsafe { libc::__errno_location() };
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            let errno: *mut libc::c_int = std::ptr::null_mut();
            if !errno.is_null() {
                unsafe {
                    *errno = 0;
                }
            }
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                let error = if !errno.is_null() && unsafe { *errno } != 0 {
                    Some(std::io::Error::last_os_error())
                } else {
                    None
                };
                return self.finish(error);
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            return Some(Ok(std::ffi::OsString::from_vec(name.to_vec())));
        }
    }
}

/// Single-daemon attachment publication custody. Uploads hold shared custody
/// from before temp creation through SQL/rollback; cleanup takes exclusive
/// custody before live store revalidation. Always acquire this before rooms.
static PUBLICATION: std::sync::RwLock<()> = std::sync::RwLock::new(());
/// Exclusive cleanup custody. Named so maintenance can take its acquisition as
/// a parameter: the daemon tries and defers, fixtures may wait.
pub(super) type CleanupGuard = std::sync::RwLockWriteGuard<'static, ()>;
pub(super) fn publication_guard() -> std::sync::RwLockReadGuard<'static, ()> {
    PUBLICATION
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
pub(super) fn try_cleanup_guard() -> Option<CleanupGuard> {
    match PUBLICATION.try_write() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}
pub(super) fn cleanup_guard() -> CleanupGuard {
    PUBLICATION
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Unsupported platforms fail closed rather than reverting to path-following I/O.
#[cfg(not(unix))]
pub(super) struct BlobDir;
#[cfg(not(unix))]
impl BlobDir {
    pub(super) fn open_root(_: &std::path::Path, _: bool) -> std::io::Result<Self> {
        Self::open(std::path::Path::new(""), false)
    }
    pub(super) fn open_child(&self, _: &std::ffi::OsStr) -> std::io::Result<Self> {
        Self::open(std::path::Path::new(""), false)
    }
    pub(super) fn metadata(&self) -> std::io::Result<std::fs::Metadata> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    pub(super) fn matches_metadata(&self, _: &std::fs::Metadata) -> std::io::Result<bool> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    pub(super) fn entry_metadata(&self, _: &std::ffi::OsStr) -> std::io::Result<std::fs::Metadata> {
        self.metadata()
    }
    pub(super) fn remove_measured(
        &self,
        _: &std::ffi::OsStr,
        _: &std::fs::Metadata,
    ) -> std::io::Result<(u64, bool)> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    pub(super) fn remove_empty_child(
        &self,
        _: &std::ffi::OsStr,
        _: &Self,
    ) -> std::io::Result<bool> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    pub(super) fn names(
        &self,
    ) -> std::io::Result<std::vec::IntoIter<std::io::Result<std::ffi::OsString>>> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    pub(super) fn open(_: &std::path::Path, _: bool) -> std::io::Result<Self> {
        Err(std::io::Error::other(
            "safe attachment storage requires Unix directory capabilities",
        ))
    }
    fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    fn remove(&self, _: &str) -> std::io::Result<()> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
    fn read(&self, _: &str, _: u64) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other("unsupported attachment storage"))
    }
}

/// Publish complete private bytes and keep directory custody through SQL cleanup.
fn write_blob(
    dir: &std::path::Path,
    path: &std::path::Path,
    body: &[u8],
) -> std::io::Result<BlobDir> {
    let custody = BlobDir::open(dir, true)?;
    let id = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| is_attachment_id(s))
        .ok_or_else(|| std::io::Error::other("invalid attachment id"))?;
    custody.write(id, body)?;
    Ok(custody)
}

/// One attachment's stored bytes, checked against the row that indexes them.
///
/// The row is the authority and the disk is a cache, so length and hash are
/// re-verified on every read: a truncated, swapped, or half-written file reads
/// as ABSENT rather than being handed back as if it were the thing that was
/// uploaded. That is O(n) with n bounded by [`MAX_ATTACHMENT_BYTES`].
///
/// `None` covers "unreadable" and "does not match" alike, because they mean the
/// same thing to every caller; the two are distinguished in the log, which is
/// where an operator needs them apart.
fn read_verified_blob(
    path: &std::path::Path,
    key: &RoomKey,
    row: &ocean_core::RoomAttachment,
) -> Option<Vec<u8>> {
    if row.byte_len > MAX_ATTACHMENT_BYTES as u64 {
        return None;
    }
    let bytes = match BlobDir::open(path.parent()?, false)
        .and_then(|dir| dir.read(&row.id, row.byte_len))
    {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(room = %key, attachment = %row.id, error = %e,
                "room attachment row has no readable bytes");
            return None;
        }
    };
    if bytes.len() as u64 != row.byte_len || format!("{:x}", Sha256::digest(&bytes)) != row.sha256 {
        tracing::warn!(room = %key, attachment = %row.id,
            "room attachment bytes disagree with the indexed row");
        return None;
    }
    Some(bytes)
}

/// Unique storage root per fixture: concurrent tests never share attachment bytes.
#[cfg(test)]
pub(super) fn write_blob_for_test(root: &std::path::Path, key: &RoomKey, id: &str, bytes: &[u8]) {
    let path = blob_path(root, key, id).expect("a test attachment id must be well-formed");
    write_blob(&room_dir(root, key), &path, bytes).expect("test blob write");
}

#[cfg(test)]
/// Unique per call: concurrent tests must not share attachment bytes.
pub(super) fn test_root() -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "ocean-test-room-attachments-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

/// The row exists but its bytes do not, or they no longer match what was
/// recorded. That is a server fault, not a client one: the caller asked for a
/// file the room says it has.
fn bytes_missing_response(key: &RoomKey, id: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "ok": false,
            "code": "attachment_bytes_missing",
            "error": format!("room '{key}' lists attachment '{id}' but its bytes are unreadable"),
        })),
    )
        .into_response()
}

fn internal_error(message: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "ok": false, "error": message })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fake_convene_state;
    use http_body_util::BodyExt;
    use ocean_store::RoomStore;

    /// One open room with a Human and an Agent on the roster. Written straight
    /// through the store rather than over the join route: these tests are about
    /// the attachment handlers, and routing the fixture through another
    /// endpoint's validation would make a change there fail here for no reason.
    fn room_with_roster(state: &AppState, key: &RoomKey) {
        state.rooms.write(|store| {
            store
                .create(key.clone(), key.as_str(), None, Utc::now())
                .expect("room fixture");
            for (id, name, kind) in [
                ("alice", "Alice", RoomParticipantKind::Human),
                ("researcher", "Researcher", RoomParticipantKind::Agent),
            ] {
                store
                    .add_participant(
                        key,
                        ocean_core::RoomParticipant {
                            id: id.into(),
                            kind,
                            display_name: name.into(),
                        },
                        Utc::now(),
                    )
                    .expect("roster fixture");
            }
        });
    }

    async fn upload(
        state: &AppState,
        key: &RoomKey,
        filename: &str,
        content_type: &str,
        uploader: &str,
        body: Vec<u8>,
    ) -> (StatusCode, serde_json::Value) {
        let (status, Json(body)) = room_upload_attachment(
            State(state.clone()),
            Path(key.as_str().to_string()),
            Query(UploadAttachmentQuery {
                filename: filename.into(),
                content_type: content_type.into(),
                uploader_id: uploader.into(),
            }),
            Bytes::from(body),
        )
        .await;
        (status, body)
    }

    async fn list(state: &AppState, key: &RoomKey) -> serde_json::Value {
        let (status, Json(body)) =
            room_list_attachments(State(state.clone()), Path(key.as_str().to_string())).await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    #[cfg(unix)]
    #[test]
    fn relative_attachment_root_uses_current_directory_as_trusted_parent() {
        assert_eq!(
            BlobDir::storage_parent(std::path::Path::new("room-attachments")).unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn blob_custody_refuses_links_oversize_and_special_files() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("attachments");
        let key = RoomKey::new("bounded");
        let id = "0123456789abcdef0123456789abcdef";
        let path = blob_path(&root, &key, id).unwrap();
        let dir = room_dir(&root, &key);
        let custody = write_blob(&dir, &path, b"safe").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(custody.read(id, 4).unwrap(), b"safe");
        // A colliding final id is not overwritten; predictable legacy temp links are untouched.
        let outside = temp.path().join("outside");
        std::fs::write(&outside, b"sentinel").unwrap();
        symlink(&outside, path.with_extension("tmp")).unwrap();
        assert!(write_blob(&dir, &path, b"replacement").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"safe");
        assert_eq!(std::fs::read(&outside).unwrap(), b"sentinel");
        custody.remove(id).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(custody.read(id, 8).is_err());
        custody.remove(id).unwrap();
        let large = std::fs::File::create(&path).unwrap();
        large.set_len(1024 * 1024 * 1024).unwrap();
        assert!(custody.read(id, 4).is_err());
        assert!(custody.read(id, MAX_ATTACHMENT_BYTES as u64 + 1).is_err());
        custody.remove(id).unwrap();
        let cpath = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        assert!(custody.read(id, 4).is_err());
        custody.remove(id).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(custody.read(id, 4).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"sentinel");
    }

    #[cfg(unix)]
    #[test]
    fn blob_directory_iteration_fuses_after_read_failure_or_eof() {
        let temp = tempfile::tempdir().unwrap();
        let root_path = temp.path().join("attachments");
        let root = BlobDir::open_root(&root_path, true).unwrap();
        let mut names = root.names().unwrap();
        assert!(names
            .finish(Some(std::io::Error::other("injected readdir failure")))
            .unwrap()
            .is_err());
        assert!(names.next().is_none());
        assert!(names.next().is_none());
        let mut empty = root.names().unwrap();
        assert!(empty.next().is_none());
        assert!(empty.next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_remove_a_replacement_empty_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root_path = temp.path().join("attachments");
        let key = RoomKey::new("empty-swap");
        let dir_path = room_dir(&root_path, &key);
        let captured = BlobDir::open(&dir_path, true).unwrap();
        let root = BlobDir::open_root(&root_path, false).unwrap();
        std::fs::rename(&dir_path, temp.path().join("captured")).unwrap();
        std::fs::create_dir(&dir_path).unwrap();
        assert!(root
            .remove_empty_child(dir_path.file_name().unwrap(), &captured)
            .is_err());
        assert!(dir_path.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn blob_cleanup_retains_directory_custody_across_path_replacement() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("attachments");
        let key = RoomKey::new("swapped");
        let id = "0123456789abcdef0123456789abcdef";
        let dir = room_dir(&root, &key);
        let path = blob_path(&root, &key, id).unwrap();
        let custody = write_blob(&dir, &path, b"ours").unwrap();
        let moved = temp.path().join("moved-room");
        std::fs::rename(&dir, &moved).unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join(id), b"sentinel").unwrap();
        symlink(&outside, &dir).unwrap();
        assert!(BlobDir::open(&dir, false).is_err());
        assert!(write_blob(&dir, &path, b"bad").is_err());
        custody.remove(id).unwrap();
        assert!(!moved.join(id).exists());
        assert_eq!(std::fs::read(outside.join(id)).unwrap(), b"sentinel");
        std::fs::remove_file(&dir).unwrap();
        std::fs::remove_dir(&root).unwrap();
        symlink(&outside, &root).unwrap();
        assert!(write_blob(&dir, &path, b"bad").is_err());
        assert_eq!(std::fs::read(outside.join(id)).unwrap(), b"sentinel");
    }

    #[test]
    fn attachment_http_precheck_does_not_authorize_a_later_agent_join() {
        for kind in [RoomParticipantKind::Agent, RoomParticipantKind::System] {
            let tmp = tempfile::tempdir().unwrap();
            let state = fake_convene_state(&tmp);
            let key = RoomKey::new("late-join");
            room_with_roster(&state, &key);
            assert!(forged_author_response(&state, &key, "late").is_none());
            // Deterministic interleaving: the HTTP precheck saw no participant;
            // another operation commits a non-human before the mutation starts.
            state
                .rooms
                .write(|store| {
                    store.add_participant(
                        &key,
                        ocean_core::RoomParticipant {
                            id: "late".into(),
                            kind,
                            display_name: "Late".into(),
                        },
                        Utc::now(),
                    )?;
                    let (existing, _) = store.add_attachment(
                        &key,
                        "0123456789abcdef0123456789abcdef",
                        "safe",
                        "text/plain",
                        4,
                        "digest",
                        "alice",
                        Utc::now(),
                    )?;
                    let before = store.get(&key)?.unwrap().transcript.len();
                    assert!(matches!(
                        store.add_human_attachment(
                            &key,
                            "1123456789abcdef0123456789abcdef",
                            "forged",
                            "text/plain",
                            4,
                            "digest",
                            "late",
                            Utc::now()
                        ),
                        Err(ocean_store::RoomStoreError::AttachmentActorNotHuman { .. })
                    ));
                    assert!(matches!(
                        store.remove_human_attachment(&key, &existing.id, "late", Utc::now()),
                        Err(ocean_store::RoomStoreError::AttachmentActorNotHuman { .. })
                    ));
                    assert_eq!(store.attachments(&key)?.len(), 1);
                    assert_eq!(store.get(&key)?.unwrap().transcript.len(), before);
                    Ok::<(), ocean_store::RoomStoreError>(())
                })
                .unwrap();
        }
    }

    /// Every file the daemon wrote anywhere under the injected root, so a test
    /// can assert both "nothing was written" and "it landed inside the hashed
    /// directory, not next to it".
    fn files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out
    }

    /// Finding B, ported: `uploader_id` is caller-asserted and only
    /// roster-checked, so without the forged-author gate a hostile local caller
    /// could attach a file AS somebody's agent. The artifact route already has
    /// this rule and it is mutation-tested; without the same test here the rule
    /// has a hole the moment attachments exist.
    /// Mutation: delete the `forged_author_response` call -> RED.
    #[tokio::test]
    async fn a_client_cannot_upload_an_attachment_as_an_agent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("forge-attachment");
        room_with_roster(&state, &key);

        let (status, body) = upload(
            &state,
            &key,
            "notes.md",
            "text/markdown",
            "researcher",
            b"agent said so".to_vec(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], json!("forged_attachment_author"));

        let listed = list(&state, &key).await;
        assert_eq!(
            listed["attachments"].as_array().map(|a| a.len()),
            Some(0),
            "a forged attachment must not exist"
        );
        assert!(
            files_under(state.room_attachments_root.as_path()).is_empty(),
            "a forged attachment must not leave bytes behind either"
        );

        // The same route still works for a human on the roster.
        let (status, _) = upload(
            &state,
            &key,
            "notes.md",
            "text/markdown",
            "alice",
            b"a human said so".to_vec(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    /// The traversal gate. The id in the URL is the blob's filename on disk, so
    /// a caller who can steer it can steer the read. Every hostile shape must be
    /// refused BEFORE any filesystem call, and nothing outside the room's own
    /// hashed directory may ever be touched.
    /// Mutation: make `blob_path` return `Some(dir.join(id))` unconditionally ->
    /// RED.
    #[tokio::test]
    async fn an_attachment_id_from_the_url_cannot_escape_the_room_directory() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("traversal");
        room_with_roster(&state, &key);
        // A real neighbour file the traversal would be aiming at.
        let root = state.room_attachments_root.clone();
        std::fs::create_dir_all(root.as_path()).unwrap();
        let secret = root.parent().unwrap().join("rooms.db");
        std::fs::write(&secret, b"not yours").unwrap();

        for hostile in [
            "../../rooms.db".to_string(),
            "..%2f..%2frooms.db".to_string(),
            "../".repeat(8) + "etc/passwd",
            "0123456789ABCDEF0123456789ABCDEF".to_string(), // right length, wrong case
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".to_string(), // right length, not hex
            "0123456789abcdef".to_string(),                 // hex, too short
        ] {
            let response = room_download_attachment(
                State(state.clone()),
                Path((key.as_str().to_string(), hostile.clone())),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "hostile id {hostile:?} must be refused on shape"
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["code"], json!("malformed_attachment_id"));

            // The delete path validates the same way, before it can unlink.
            let (status, Json(body)) = room_delete_attachment(
                State(state.clone()),
                Path((key.as_str().to_string(), hostile.clone())),
                Query(DeleteAttachmentQuery {
                    actor_id: "alice".into(),
                }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["code"], json!("malformed_attachment_id"));
        }

        assert!(secret.exists(), "the neighbour file must be untouched");
        assert_eq!(std::fs::read(&secret).unwrap(), b"not yours");
        assert!(
            files_under(root.as_path()).is_empty(),
            "no traversal attempt may create anything under the attachment root"
        );
    }

    /// A room key is an unvalidated free-form string (`RoomKey::new` is
    /// `Self(value.into())`), so guarding only the attachment id and then joining
    /// the raw key would reintroduce traversal one level up. The directory is
    /// derived from a hash, so a hostile key is just another 64-hex name.
    /// Mutation: make `room_dir` join `key.as_str()` -> RED.
    #[tokio::test]
    async fn a_hostile_room_key_never_becomes_a_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("../../../etc/hostile");
        room_with_roster(&state, &key);

        let (status, body) = upload(
            &state,
            &key,
            "spec.md",
            "text/markdown",
            "alice",
            b"contents".to_vec(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "body: {body}");

        let root = state.room_attachments_root.clone();
        let files = files_under(root.as_path());
        assert_eq!(files.len(), 1, "exactly one blob, under the root");
        let parent = files[0].parent().unwrap();
        assert_eq!(
            parent.parent().unwrap(),
            root.as_path(),
            "the blob's directory must be an immediate child of the root"
        );
        let dir_name = parent.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            dir_name.len(),
            64,
            "the room directory is a sha256 hex name"
        );
        assert!(dir_name.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    /// The cap has to refuse, not truncate, and it has to refuse before writing
    /// anything — otherwise an oversized upload costs disk on its way to a 413.
    /// Mutation: delete the `body.len() > MAX_ATTACHMENT_BYTES` arm -> RED.
    #[tokio::test]
    async fn an_oversized_upload_is_refused_and_writes_nothing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("too-big");
        room_with_roster(&state, &key);

        let (status, body) = upload(
            &state,
            &key,
            "huge.bin",
            "application/octet-stream",
            "alice",
            vec![7u8; MAX_ATTACHMENT_BYTES + 1],
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body["code"], json!("attachment_too_large"));
        assert_eq!(body["max_bytes"], json!(MAX_ATTACHMENT_BYTES));

        let listed = list(&state, &key).await;
        assert_eq!(listed["attachments"].as_array().map(|a| a.len()), Some(0));
        assert!(
            files_under(state.room_attachments_root.as_path()).is_empty(),
            "an oversized upload must not cost a byte of disk"
        );

        // Exactly at the cap is allowed — the boundary is inclusive.
        let (status, _) = upload(
            &state,
            &key,
            "exact.bin",
            "application/octet-stream",
            "alice",
            vec![7u8; MAX_ATTACHMENT_BYTES],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    /// The brief's last sentence, made executable: the declaration is recorded
    /// and never acted on. Reflecting an uploader-chosen `text/html` on a
    /// download would be stored XSS against ocean-surface, which the daemon
    /// serves.
    /// Mutation: echo `row.content_type` in the response `Content-Type` -> RED.
    #[tokio::test]
    async fn a_declared_content_type_is_recorded_but_never_served() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("declared-type");
        room_with_roster(&state, &key);

        let (status, body) = upload(
            &state,
            &key,
            "payload.html",
            "text/html",
            "alice",
            b"<script>alert(1)</script>".to_vec(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["attachment"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            body["attachment"]["content_type"],
            json!("text/html"),
            "the declaration IS recorded — a client can still show a sensible icon"
        );

        let response =
            room_download_attachment(State(state.clone()), Path((key.as_str().to_string(), id)))
                .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream",
            "the declared type must never be echoed back"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
    }

    /// The narrowing of rule 2, made executable. Every payload here is uploaded
    /// DECLARED `application/octet-stream` and comes back as something more
    /// specific, which only a derivation from the bytes can do — so this passing
    /// while the declared-type test above also passes is the whole rule: the
    /// declaration is ignored, the bytes are not.
    /// Mutation: return `None` unconditionally from `sniff_image_content_type`
    /// -> RED.
    #[tokio::test]
    async fn an_image_is_served_the_type_its_own_bytes_prove() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("sniffed-images");
        room_with_roster(&state, &key);

        for (filename, bytes, expected) in [
            (
                "shot.png",
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR....".to_vec(),
                "image/png",
            ),
            (
                "shot.jpg",
                b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01".to_vec(),
                "image/jpeg",
            ),
            (
                "shot.gif",
                b"GIF89a\x01\x00\x01\x00\x00\x00".to_vec(),
                "image/gif",
            ),
            (
                "shot.webp",
                b"RIFF\x1a\x00\x00\x00WEBPVP8 ....".to_vec(),
                "image/webp",
            ),
        ] {
            let (status, body) = upload(
                &state,
                &key,
                filename,
                "application/octet-stream",
                "alice",
                bytes.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            let id = body["attachment"]["id"].as_str().unwrap().to_string();

            let response = room_download_attachment(
                State(state.clone()),
                Path((key.as_str().to_string(), id)),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                expected,
                "{filename} must be served the type its own bytes prove"
            );
            assert_eq!(
                response
                    .headers()
                    .get(header::X_CONTENT_TYPE_OPTIONS)
                    .unwrap(),
                "nosniff",
                "nosniff is what keeps a derived type from being an escalation"
            );
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_DISPOSITION)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                format!("attachment; filename=\"{filename}\""),
                "an <img src> renders regardless, so the navigation defence stays"
            );
            let served = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(served.as_ref(), bytes.as_slice());
        }
    }

    /// The mirror of the declared-type test, and the reason the allowlist is
    /// closed: DECLARING `image/png` buys nothing, because only the bytes are
    /// consulted and none of these are on the list. SVG is the one that matters
    /// most — it is the scriptable image format, so it must fall through here
    /// forever.
    /// Mutation: fall back to `row.content_type` instead of octet-stream -> RED.
    #[tokio::test]
    async fn bytes_that_are_not_an_image_stay_octet_stream_however_they_are_declared() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("not-an-image");
        room_with_roster(&state, &key);

        for (filename, declared, bytes) in [
            // Declared an image; the bytes are script.
            (
                "liar.png",
                "image/png",
                b"<script>alert(1)</script>".to_vec(),
            ),
            // Two bytes: a truncated prefix of the PNG signature, and shorter
            // than every signature on the list.
            ("truncated.png", "image/png", b"\x89P".to_vec()),
            // `RIFF` with something other than `WEBP` in the gap.
            (
                "clip.avi",
                "video/x-msvideo",
                b"RIFF\x24\x00\x00\x00AVI LIST".to_vec(),
            ),
            // Scriptable, and signature-less: it could not be admitted even if
            // someone wanted to.
            (
                "logo.svg",
                "image/svg+xml",
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>".to_vec(),
            ),
        ] {
            let (status, body) =
                upload(&state, &key, filename, declared, "alice", bytes.clone()).await;
            assert_eq!(status, StatusCode::CREATED);
            let id = body["attachment"]["id"].as_str().unwrap().to_string();

            let response = room_download_attachment(
                State(state.clone()),
                Path((key.as_str().to_string(), id)),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                "application/octet-stream",
                "{filename} declared {declared} is not on the allowlist"
            );
            assert_eq!(
                response
                    .headers()
                    .get(header::X_CONTENT_TYPE_OPTIONS)
                    .unwrap(),
                "nosniff"
            );
            let served = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(served.as_ref(), bytes.as_slice());
        }
    }

    /// Two ways to get a magic-byte check wrong: match too eagerly, or index
    /// past the end of a short file. `RIFF` without `WEBP` in the gap is the
    /// first — every WAV and AVI opens with it. An eleven-byte `RIFF` header is
    /// the second: one byte short of the window the WebP arm reads, and the only
    /// input in this module that can panic a handler rather than merely answer
    /// wrongly.
    /// Mutation: drop the `bytes.len() >= 12` guard -> the eleven-byte case
    /// panics -> RED.
    #[test]
    fn the_derived_type_allowlist_is_closed_and_never_reads_past_the_end() {
        assert_eq!(
            sniff_image_content_type(b"GIF87a\x01\x00"),
            Some("image/gif"),
            "the older GIF version is on the list too"
        );
        assert_eq!(sniff_image_content_type(b""), None);
        assert_eq!(sniff_image_content_type(b"RIFF"), None);
        assert_eq!(
            sniff_image_content_type(b"RIFF\x00\x00\x00\x00WEB"),
            None,
            "eleven bytes is one short of the WebP window"
        );
        assert_eq!(
            sniff_image_content_type(b"RIFF\x00\x00\x00\x00WAVEfmt "),
            None,
            "a WAV opens with RIFF and is not an image"
        );
        assert_eq!(
            sniff_image_content_type(b"\x89PN"),
            None,
            "a truncated signature is not a match"
        );
    }

    /// The product claim: what goes in comes back out, byte for byte, with the
    /// room's history saying it happened.
    #[tokio::test]
    async fn a_downloaded_attachment_round_trips_its_bytes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("round-trip");
        room_with_roster(&state, &key);
        let contents: Vec<u8> = (0u8..=255).cycle().take(50_000).collect();

        let (status, body) = upload(
            &state,
            &key,
            "spec.pdf",
            "application/pdf",
            "alice",
            contents.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["attachment"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["attachment"]["byte_len"], json!(contents.len()));

        let listed = list(&state, &key).await;
        assert_eq!(listed["attachments"].as_array().map(|a| a.len()), Some(1));
        assert_eq!(listed["attachments"][0]["filename"], json!("spec.pdf"));

        let response = room_download_attachment(
            State(state.clone()),
            Path((key.as_str().to_string(), id.clone())),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_DISPOSITION).unwrap(),
            "attachment; filename=\"spec.pdf\""
        );
        let served = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(served.as_ref(), contents.as_slice());

        // The room explains itself without anyone reading the attachment list.
        let transcript = state
            .rooms
            .read(|store| store.transcript(&key, None))
            .unwrap();
        assert!(
            transcript
                .iter()
                .any(|m| m.body.contains("spec.pdf") && m.body.contains("50000")),
            "the transcript must record the attachment: {transcript:?}"
        );
    }

    /// The same round trip with a name a header cannot spell. The status was
    /// always 200, so asserting it proves nothing — the header is the subject.
    /// What the handler used to send was raw UTF-8 in a parameter that declares
    /// no charset, which two of the three major browsers save as `cafÃ©.png`.
    /// Mutation: `format!` `row.filename` into the header -> RED on the value.
    #[tokio::test]
    async fn a_non_ascii_filename_still_gets_a_content_disposition() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("accented");
        room_with_roster(&state, &key);

        // Decomposed: `e` plus a combining acute. The accent is a code point
        // `HeaderValue::from_str` refuses outright.
        let filename = "cafe\u{301}.png";
        let bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR....".to_vec();
        let (status, body) =
            upload(&state, &key, filename, "image/png", "alice", bytes.clone()).await;
        assert_eq!(status, StatusCode::CREATED, "body: {body}");
        let id = body["attachment"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            body["attachment"]["filename"],
            json!(filename),
            "the row keeps the name the uploader gave it; only the header encodes"
        );

        let response =
            room_download_attachment(State(state.clone()), Path((key.as_str().to_string(), id)))
                .await;
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .expect("a name this header cannot spell must cost the spelling, not the header")
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            disposition, "attachment; filename=\"cafe_.png\"; filename*=UTF-8''cafe%CC%81.png",
            "a client that ignores filename* still gets a usable .png name"
        );
        assert!(
            disposition.starts_with("attachment;"),
            "the top-level-navigation defence is the point of the header"
        );

        // The sniffed-image branch is the one that leans on it hardest.
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        let served = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(served.as_ref(), bytes.as_slice());
    }

    /// A mis-uploaded file must be removable: row gone, bytes gone, and the room
    /// able to say who removed it.
    /// Mutation: delete the `remove_file` call -> the bytes survive -> RED.
    #[tokio::test]
    async fn deleting_an_attachment_removes_the_row_the_bytes_and_leaves_a_marker() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("removable");
        room_with_roster(&state, &key);

        let (_, body) = upload(
            &state,
            &key,
            "oops.png",
            "image/png",
            "alice",
            b"wrong file".to_vec(),
        )
        .await;
        let id = body["attachment"]["id"].as_str().unwrap().to_string();
        assert_eq!(files_under(state.room_attachments_root.as_path()).len(), 1);

        let (status, body) = room_delete_attachment(
            State(state.clone()),
            Path((key.as_str().to_string(), id.clone())),
            Query(DeleteAttachmentQuery {
                actor_id: "alice".into(),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["removed"]["filename"], json!("oops.png"));

        let listed = list(&state, &key).await;
        assert_eq!(listed["attachments"].as_array().map(|a| a.len()), Some(0));
        assert!(
            files_under(state.room_attachments_root.as_path()).is_empty(),
            "the bytes must go with the row"
        );
        let transcript = state
            .rooms
            .read(|store| store.transcript(&key, None))
            .unwrap();
        assert!(
            transcript
                .iter()
                .any(|m| m.body.contains("alice") && m.body.contains("removed")),
            "the transcript must record who removed it: {transcript:?}"
        );

        // A second delete is a typed 404, not a silent success.
        let (status, body) = room_delete_attachment(
            State(state.clone()),
            Path((key.as_str().to_string(), id)),
            Query(DeleteAttachmentQuery {
                actor_id: "alice".into(),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["ok"], json!(false));
    }

    /// The bytes-before-row order has one obligation: when the row fails, the
    /// bytes do not linger. Here the room exists for the pre-check but the
    /// uploader is not on the roster, so the store refuses inside its
    /// transaction — after the blob is already on disk.
    /// Mutation: delete the `remove_file` in the `Err` arm -> an orphan blob
    /// survives -> RED.
    #[tokio::test]
    async fn a_store_failure_after_the_blob_write_leaves_no_orphan_bytes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("orphan-check");
        room_with_roster(&state, &key);

        let (status, _) = upload(
            &state,
            &key,
            "spec.md",
            "text/markdown",
            "stranger",
            b"who are you".to_vec(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "a non-roster uploader is refused by the store"
        );
        let listed = list(&state, &key).await;
        assert_eq!(listed["attachments"].as_array().map(|a| a.len()), Some(0));
        assert!(
            files_under(state.room_attachments_root.as_path()).is_empty(),
            "a refused row must not leave its bytes behind"
        );
    }

    /// A download must never serve bytes the row does not vouch for. The row is
    /// the authority; the disk is a cache that can be truncated, swapped, or
    /// half-written.
    /// Mutation: delete the length/sha comparison -> the tampered bytes are
    /// served with a 200 -> RED.
    #[tokio::test]
    async fn tampered_bytes_are_refused_rather_than_served() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = fake_convene_state(&tmp);
        let key = RoomKey::new("tampered");
        room_with_roster(&state, &key);

        let (_, body) = upload(
            &state,
            &key,
            "spec.md",
            "text/markdown",
            "alice",
            b"the real spec".to_vec(),
        )
        .await;
        let id = body["attachment"]["id"].as_str().unwrap().to_string();

        let files = files_under(state.room_attachments_root.as_path());
        assert_eq!(files.len(), 1);
        std::fs::write(&files[0], b"the fake spec").unwrap(); // same length, different bytes

        let response =
            room_download_attachment(State(state.clone()), Path((key.as_str().to_string(), id)))
                .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], json!("attachment_bytes_missing"));
    }

    /// A filename is display-only, but it still reaches a header and a transcript
    /// line, so it must not be able to carry a control character or a quote into
    /// either. `.`/`..` are refused outright even though the filename never
    /// becomes a path — cheap, and it keeps the value meaningless as a path if
    /// someone later mistakes it for one.
    #[test]
    fn a_filename_cannot_carry_a_path_a_quote_or_a_control_character() {
        assert_eq!(sanitize_filename("spec.md").as_deref(), Some("spec.md"));
        assert_eq!(
            sanitize_filename("/etc/passwd").as_deref(),
            Some("passwd"),
            "a directory prefix is dropped, not honoured"
        );
        assert_eq!(
            sanitize_filename("C:\\Users\\x\\spec.md").as_deref(),
            Some("spec.md")
        );
        assert_eq!(
            sanitize_filename("a\r\nX-Evil: 1").as_deref(),
            Some("aX-Evil: 1"),
            "control characters are stripped so a header cannot be split"
        );
        assert_eq!(
            sanitize_filename("a\"; filename=\"b").as_deref(),
            Some("a; filename=b"),
            "quotes cannot break out of the Content-Disposition parameter"
        );
        assert_eq!(sanitize_filename("..").as_deref(), None);
        assert_eq!(sanitize_filename(".").as_deref(), None);
        assert_eq!(sanitize_filename("").as_deref(), None);
        assert_eq!(sanitize_filename("   ").as_deref(), None);
        assert_eq!(
            sanitize_filename(&"x".repeat(500)).map(|f| f.len()),
            Some(MAX_FILENAME_LEN)
        );
    }

    /// `sanitize_filename` keeps non-ASCII on purpose, so the header builder is
    /// the only thing between `café.png` and a header no client reads back as
    /// `café.png`. Every name must produce a header, that header must be
    /// unambiguous ASCII, and the UTF-8 name must round-trip through
    /// `filename*`.
    /// Mutation: drop the `filename*` parameter -> the round trip -> RED.
    /// Mutation: `format!` the name into `filename=` -> raw obs-text, `to_str`
    /// fails -> RED.
    #[test]
    fn a_filename_a_header_cannot_spell_still_produces_one() {
        let id = "0123456789abcdef0123456789abcdef";

        // The plain case is unchanged: one parameter, no encoding theatre.
        assert_eq!(
            content_disposition("spec.pdf", id),
            "attachment; filename=\"spec.pdf\""
        );
        assert_eq!(
            content_disposition("q3 notes.md", id),
            "attachment; filename=\"q3 notes.md\"",
            "a space is legal inside the quoted-string and needs no escaping"
        );

        // The canonical break: a decomposed `é` is `e` plus a combining acute.
        // `HeaderValue` ACCEPTS those bytes — they are RFC 9110 obs-text — which
        // is precisely why formatting is not good enough: the value reaches the
        // wire carrying a charset it never declares, and Firefox and Chrome read
        // it as Latin-1. `to_str` refusing it is that ambiguity, made visible.
        let decomposed = "cafe\u{301}.png";
        let naive = HeaderValue::from_str(&format!("attachment; filename=\"{decomposed}\""))
            .expect("obs-text is accepted, so the naive version fails silently, not loudly");
        assert!(
            naive.to_str().is_err(),
            "the naive header is not text any client can agree on"
        );

        // A byte `from_str` really does refuse. This is the arm the old
        // `if let Ok(..)` swallowed, dropping the header entirely.
        assert!(
            HeaderValue::from_str("attachment; filename=\"a\u{7f}b\"").is_err(),
            "0x7f is the boundary the omission path lived on"
        );
        assert_eq!(
            content_disposition("a\u{7f}b.png", id),
            "attachment; filename=\"a_b.png\"; filename*=UTF-8''a%7Fb.png",
            "a refused byte must cost the byte, not the header"
        );

        let header = content_disposition(decomposed, id);
        let value = header.to_str().expect("the header must be visible ASCII");
        assert_eq!(
            value, "attachment; filename=\"cafe_.png\"; filename*=UTF-8''cafe%CC%81.png",
            "the ASCII parameter keeps the extension, the encoded one keeps the name"
        );

        // `filename*` is only worth emitting if it round-trips.
        let encoded = value.split("filename*=UTF-8''").nth(1).unwrap();
        assert_eq!(percent_decode(encoded), decomposed.as_bytes());

        // Precomposed, a name with no ASCII at all, and one carrying a literal
        // `%` that must not be mistaken for an escape it did not write.
        for name in [
            "café.png",
            "日本語.png",
            "√",
            "100% café.txt",
            "naïve v2.pdf",
        ] {
            let header = content_disposition(name, id);
            let value = header.to_str().expect("visible ASCII");
            let encoded = value
                .split("filename*=UTF-8''")
                .nth(1)
                .unwrap_or_else(|| panic!("{name} must carry filename*: {value}"));
            assert_eq!(
                percent_decode(encoded),
                name.as_bytes(),
                "{name} must survive the encoding"
            );
        }

        // A row holding a name with nothing spellable left in it at all still
        // has to name the blob.
        assert_eq!(
            content_disposition("", id),
            format!("attachment; filename=\"{id}\""),
            "the id is the last resort the module has always promised"
        );
        assert_eq!(
            content_disposition("   ", id),
            format!("attachment; filename=\"{id}\"")
        );
    }

    /// Undoes `content_disposition`'s RFC 5987 encoding. Test-only: nothing in
    /// the daemon consumes this header, so a decoder in the module itself would
    /// be dead code kept alive by its own test.
    fn percent_decode(value: &str) -> Vec<u8> {
        let bytes = value.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        out
    }

    /// The declared type is stored, so its SHAPE is the only thing that has to
    /// be bounded — an unbounded or newline-bearing value would ride into logs
    /// and rendered views.
    #[test]
    fn a_declared_content_type_must_be_bounded_visible_ascii() {
        assert!(is_storable_content_type("text/markdown"));
        assert!(is_storable_content_type("text/plain; charset=utf-8"));
        assert!(!is_storable_content_type(""));
        assert!(!is_storable_content_type("text/html\nX-Evil: 1"));
        assert!(!is_storable_content_type(
            &"x".repeat(MAX_CONTENT_TYPE_LEN + 1)
        ));
    }

    /// Minted ids satisfy the validator that guards the filesystem. If these two
    /// ever disagree, every upload 500s — which is the safe direction, but this
    /// keeps it from happening at all.
    #[test]
    fn every_minted_id_passes_the_path_validator() {
        for _ in 0..64 {
            let id = mint_attachment_id();
            assert!(is_attachment_id(&id), "minted a bad id: {id}");
        }
    }
}
