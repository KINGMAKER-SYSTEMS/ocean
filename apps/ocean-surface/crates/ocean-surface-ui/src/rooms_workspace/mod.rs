//! Slack-style persistent Rooms workspace: focus-first.
//!
//! Left rail (room list + create), center rail (header + transcript + docked
//! composer), and the room details drawer (design
//! `OCEAN_ROOMS_DESIGN_DIRECTION.md` §5): there is no permanent right rail.
//! Members, Files, Search and the thread panel open on explicit intent in one
//! slide-over (`.rooms-workspace__right`) at every width; only the thread
//! panel docks inline at or above 1280px (§7). Renders against the existing
//! CSS classes in `styles/rooms-workspace.css` and the existing
//! [`crate::rooms::Rooms`] signals and API surface. Mounted as the default
//! web+Tauri collaboration surface in [`crate::app`]; the legacy
//! RoomStage/RoomsPanel components in rooms.rs are deleted.
//!
//! Submodules own the pure helpers (each with its unit tests) and the
//! extracted components; this module owns `RoomsWorkspace`, the shared
//! signals and Effects that must outlive re-renders, and the transcript.
//! Room context files (`attachments.rs`) are the drawer's Files mode plus
//! the composer's attach control, against the daemon's attachment routes.
//! The drawer's default-folder row (`workspace_binding.rs`) and the create
//! form share one daemon-catalogue directory picker (`working_directory.rs`).

mod access;
mod agents;
mod attachments;
mod banners;
mod composer;
mod format;
mod members;
mod mentions;
mod notes;
mod read_cursor;
mod renewal;
mod room_list;
mod sent;
#[cfg(test)]
mod test_support;
mod threads;
mod working_directory;
mod workspace_binding;

use futures_util::future::AbortHandle;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::daemon::kept;
use crate::device::Feature;
use crate::older::ReadBack;
use crate::room_messages;
use crate::rooms::{author_display_name, local_speaker_id, Posted, RoomMessage, Rooms};

pub(crate) use access::access_allows_sharing;
use access::{access_allows_thread_writes, access_allows_writes, local_store_write_gate};
use agents::{ConsentSheet, InvokeMenu};
use attachments::{AttachmentInput, FilesPanel, RoomAttachmentsState};
use banners::{AccessStateBanner, InviteResult, OutboxPanel, PendingInviteBanner};
use composer::{
    clear_confirmed_room_draft, message_send_admitted, normalized_message_body,
    outbox_matches_failed_message, retire_pending_room_send, room_draft_identity,
    should_clear_composer, transition_room_draft, ChannelComposer, PendingReplies,
    PendingRoomSends, RoomDraftIdentity, RoomDrafts,
};
use format::{author_kind_badge, avatar_identity_class, canonical_wire_clock_time, today_day_key};
use members::MembersPanel;
use mentions::{mention_roster, MentionState};
use notes::NotesSection;
use read_cursor::{
    applied_read_seq, first_unread_root_seq, read_advance_needs_queue, read_advance_request,
    ready_read_target, transcript_is_near_bottom, transcript_pass_action, transcript_read_hydrated,
    ReadAdvanceRequest, TranscriptPassAction,
};
use room_list::RoomListRail;
use sent::{forget_sent, is_there, last_sent, send_from, PendingRoomSend};
use threads::{
    is_thread_open, reply_counts, should_show_thread_button, show_transcript_empty, timeline_roots,
    ThreadPanel,
};
use workspace_binding::DefaultFolderSection;

// ── Production helpers (testable directly, called from Effects) ─

/// Search may find a root before the room's replay has hydrated it.
fn queue_search_thread(rooms: Rooms, root: u64) {
    if let Some(key) = rooms.open_key.get_untracked() {
        rooms
            .focus_thread
            .set(Some((rooms.url.get_untracked(), key, root)));
    }
}

/// Toggle a boolean signal — the exact logic consumed by hamburger
/// drawer open/close clicks.
fn toggle_drawer(current: bool) -> bool {
    !current
}

/// Escape behavior owned by the Rooms workspace. Only a visible compact
/// drawer is handled here; every other Escape bubbles to the app-level
/// topmost-surface hierarchy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactEscapeAction {
    CloseDrawer,
}

fn compact_escape_action(
    is_compact: bool,
    drawer_open: bool,
    default_prevented: bool,
) -> Option<CompactEscapeAction> {
    if is_compact && drawer_open && !default_prevented {
        Some(CompactEscapeAction::CloseDrawer)
    } else {
        None
    }
}

/// Keep this aligned with the compact media queries in
/// `styles/rooms-workspace.css` and Tauri's minimum window width.
fn rooms_layout_is_compact() -> bool {
    web_sys::window()
        .and_then(|window| window.inner_width().ok())
        .and_then(|width| width.as_f64())
        .is_some_and(|width| width <= 650.0)
}

fn right_rail_escape(open: bool, default_prevented: bool) -> bool {
    open && !default_prevented
}

/// People and agents the header's members pill counts for the open room: the
/// daemon roster in a Local room, the access projection's members elsewhere
/// (the same two sources the Members section lists). `None` while nothing has
/// loaded, so the pill shows no number rather than a false zero.
fn members_pill_count(
    room: Option<&crate::rooms::Room>,
    access: Option<&crate::rooms::RoomAccessProjection>,
) -> Option<usize> {
    match access {
        Some(access) if access.state == crate::rooms::RoomAccessState::Local => {
            room.map(|room| room.participants.len())
        }
        Some(access) => Some(access.members.len()),
        None => None,
    }
}

/// Display name for an author/member id in the open room (tracked, so a late
/// roster load or an owner rename re-renders names in place).
fn author_name(rooms: Rooms, id: &str) -> String {
    author_display_name(
        rooms.open_room.get().as_ref(),
        rooms.access.get().as_ref(),
        id,
    )
}

/// Who this surface speaks as in the open room (untracked read), or empty
/// while the owner identity or federated member projection is still loading.
fn speaker_id(rooms: Rooms) -> String {
    local_speaker_id(
        rooms.access.get_untracked().as_ref(),
        rooms.identity_id.get_untracked(),
    )
    .unwrap_or_default()
}

// ── Component ─────────────────────────────────────────────────────────

/// Full-screen focus-first rooms workspace.
///
/// Takes a [`Rooms`] handle (Clone, Copy) and drives:
///
/// - **Left:** room list with active highlight, new-room create entry.
/// - **Center:** selected room header, message timeline, docked composer,
///   status line.
/// - **Details drawer:** members (with the default-folder row), files,
///   search and the thread panel, each off-canvas until explicitly opened so
///   the conversation keeps the working area. Opened by the header members
///   pill, the overflow's Members/Files items, the search icon and the
///   thread toggles; closed by its control, the scrim or Escape.
///
/// At 650px and below, a compact top nav reveals the hidden left rail so the
/// reader is never stranded with no room navigation, and the drawer is a
/// full-screen sheet. Tauri can reach this at its matching minimum window
/// width.
#[component]
pub fn RoomsWorkspace(
    rooms: Rooms,
    /// The owner's daemon handle; work cards render agent-session steps with
    /// the session transcript's own components.
    daemon: crate::daemon::Daemon,
    /// Called when the user wants to leave the Rooms workspace entirely
    /// (e.g. switch to Direct Messages). If `None` the close button is
    /// hidden.
    #[prop(optional)]
    on_close: Option<Callback<()>>,
) -> impl IntoView {
    let projects: Signal<Vec<crate::daemon::ProjectInfo>> = daemon.projects.into();
    let daemon_sv = StoredValue::new(daemon);
    // Toggle for narrow-screen left-rail visibility.
    let show_left_rail = RwSignal::new(false);

    // Refresh owner identity and room list when bootstrap resolves the origin.
    let list_follower = StoredValue::new(None::<AbortHandle>);
    let stop_following = move || {
        if let Some(Some(follower)) = list_follower.try_update_value(Option::take) {
            follower.abort();
        }
    };
    Effect::new(move |_| {
        let _origin = rooms.url.get();
        rooms.sync_room_origin();
        rooms.fetch_me();
        stop_following();
        list_follower.set_value(Some(rooms.follow_list()));
    });

    // ── Center-rail: composer signal + focus/scroll refs ────────────────
    let open_room = room_draft_identity(rooms.url.get_untracked(), rooms.open_key.get_untracked());
    let composer = RwSignal::new(
        open_room
            .as_ref()
            .map(RoomDraftIdentity::kept_draft)
            .unwrap_or_default(),
    );
    let room_drafts = RwSignal::new(RoomDrafts::new());
    let pending_room_sends = RwSignal::new(PendingRoomSends::new());
    let active_draft_room = RwSignal::new(open_room);
    Effect::new(move |_| {
        let next = room_draft_identity(rooms.url.get(), rooms.open_key.get());
        let mut current = active_draft_room.get_untracked();
        let mut visible = composer.get_untracked();
        let mut drafts = room_drafts.get_untracked();
        transition_room_draft(&mut drafts, &mut current, &mut visible, next);
        room_drafts.set(drafts);
        composer.set(visible);
        active_draft_room.set(current);
    });
    Effect::new(move |_| {
        let Some(identity) = active_draft_room.get() else {
            return;
        };
        let visible = composer.get();
        room_drafts.update(|drafts| {
            drafts.insert(identity, visible);
        });
    });
    Effect::new(move |_| {
        room_drafts.with(|drafts| {
            for (room, draft) in drafts {
                room.keep_draft(draft);
            }
        });
    });
    let thread_composer = RwSignal::new(String::new());
    let selected_thread_root_seq = RwSignal::new(None::<u64>);
    let open_thread_place = Signal::derive(move || {
        let root = selected_thread_root_seq.get()?;
        Some(active_draft_room.get()?.thread(root))
    });
    kept::follow(thread_composer, open_thread_place, || ());
    // Team-platform P6: the right rail shows search when no thread is open.
    let search_open = RwSignal::new(false);
    let members_open = RwSignal::new(false);
    // Room context files: the right rail's Files mode, opened from the
    // overflow like Members. The attachments state lives at this scope for
    // the same reason the close state does — the center and right rails
    // re-render on room state, and an upload's in-flight flag rebuilt
    // mid-request would re-enable the control during its own upload.
    let files_open = RwSignal::new(false);
    let attachments = RoomAttachmentsState::new(rooms);
    let overflow_ref: NodeRef<leptos::html::Button> = NodeRef::new();
    // The close confirmation's state (DoD 4.3) lives here, not in the header
    // closure below: that closure is rebuilt on every `open_room` write, and an
    // in-flight flag rebuilt by one would re-enable the button during its own
    // close. The dialog mounts at this scope for the same reason.
    let close_control = crate::room_close::RoomCloseState::new(overflow_ref);
    let right_close_ref: NodeRef<leptos::html::Button> = NodeRef::new();
    let right_return_focus =
        StoredValue::new(send_wrapper::SendWrapper::new(None::<web_sys::HtmlElement>));
    let remember_right_focus = move |target: Option<web_sys::EventTarget>| {
        let focused = target
            .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
            .or_else(|| {
                web_sys::window()
                    .and_then(|window| window.document())
                    .and_then(|document| document.active_element())
                    .filter(|element| !matches!(element.tag_name().as_str(), "BODY" | "HTML"))
                    .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
            });
        right_return_focus.set_value(send_wrapper::SendWrapper::new(focused));
    };
    let right_open = move || {
        members_open.get()
            || search_open.get()
            || files_open.get()
            || selected_thread_root_seq.get().is_some()
    };
    let close_right = move || {
        members_open.set(false);
        search_open.set(false);
        files_open.set(false);
        selected_thread_root_seq.set(None);
        let restored = right_return_focus.with_value(|element| {
            element
                .as_ref()
                .is_some_and(|element| element.is_connected() && element.focus().is_ok())
        });
        if !restored {
            if let Some(trigger) = overflow_ref.get() {
                let _ = trigger.focus();
            }
        }
    };
    // Stamp presentation state with the room admission, including a same-key
    // close/reopen batched before this Effect runs. Never carry an overlay to
    // another room or daemon origin.
    Effect::new(move |previous: Option<(String, Option<String>, u64)>| {
        let admission = (
            rooms.url.get(),
            rooms.open_key.get(),
            rooms.generation_snapshot(),
        );
        if previous
            .as_ref()
            .is_some_and(|previous| previous != &admission)
        {
            members_open.set(false);
            search_open.set(false);
            files_open.set(false);
            selected_thread_root_seq.set(None);
            right_return_focus.set_value(send_wrapper::SendWrapper::new(None));
            // Files belong to the room they were listed for: retire the list,
            // its ticket and any upload in flight with the admission.
            attachments.reset();
        }
        admission
    });
    Effect::new(move |_| {
        // Every rail is an explicit reveal, including the docked desktop rail.
        // Safari does not focus mouse-clicked buttons by default; move focus
        // inside so Escape reaches this workspace before the global handler.
        if right_open() {
            request_animation_frame(move || {
                if right_open() {
                    if let Some(close) = right_close_ref.get() {
                        let _ = close.focus();
                    }
                }
            });
        }
    });
    // An inbox or search pick asks for a thread; open it once it is here. One
    // from before the loaded rows is read by itself.
    Effect::new(move |_| {
        if let Some(root) = rooms.take_pending_thread_focus() {
            remember_right_focus(None);
            members_open.set(false);
            search_open.set(false);
            files_open.set(false);
            selected_thread_root_seq.set(Some(root));
        } else if let Some(root) = rooms.pending_focus_to_read() {
            rooms.read_picked_thread(root);
        }
    });
    let open_thread = Memo::new(move |_| {
        selected_thread_root_seq
            .get()
            .map(|root| rooms.thread(root))
            .unwrap_or_default()
    });
    let open_thread_root = Memo::new(move |_| open_thread.with(|rows| rows.first().cloned()));
    let pending_replies = RwSignal::new(PendingReplies::new());
    let thread_send_in_flight = Memo::new(move |_| {
        let root = selected_thread_root_seq.get();
        root.is_some_and(|root| pending_replies.with(|pending| pending.contains_key(&root)))
    });
    let copied_invite_link = RwSignal::new(None::<String>);
    let invite_copy_error = RwSignal::new(None::<(String, String)>);
    let list_ref: NodeRef<leptos::html::Div> = NodeRef::new();

    // Mention truth source: the open room's daemon-provided roster ids.
    // room_markdown highlights @id ONLY when it resolves here.
    let member_ids = Memo::new(move |_| {
        let local_participants = rooms
            .open_room
            .get()
            .map(|room| room.participants)
            .unwrap_or_default();
        mention_roster(&local_participants, rooms.access.get().as_ref())
            .into_iter()
            .map(|participant| participant.id)
            .collect::<std::collections::HashSet<_>>()
    });
    let mobile_toggle_ref: NodeRef<leptos::html::Button> = NodeRef::new();

    let roots = Memo::new(move |_| rooms.transcript.with(|rows| timeline_roots(rows)));
    let reply_counts = Memo::new(move |_| rooms.transcript.with(|rows| reply_counts(rows)));

    // Root row the "new messages" divider sits above, from the baseline
    // `Rooms::open_room` locked for this room. Computed over the same visible
    // roots as the timeline so a hidden audit row cannot swallow the divider.
    let first_unread_seq = Memo::new(move |_| {
        let baseline = match rooms.unread_baseline.get() {
            Some((key, baseline)) if rooms.open_key.get().as_deref() == Some(key.as_str()) => {
                baseline
            }
            _ => return None,
        };
        roots.with(|roots| first_unread_root_seq(roots, baseline, rooms.access.get().as_ref()))
    });

    // ── Mention autosuggest state (channel + thread composers) ──
    let mention = MentionState::new(rooms);
    let thread_mention = MentionState::new(rooms);

    // Keep transcript pinned to newest message. When the reader has
    // scrolled up, never yank them — surface the missed append as a
    // "New messages" jump affordance instead (client scroll state only;
    // this is not read-cursor "unread" state).
    let transcript = rooms.transcript;
    let new_below = RwSignal::new(false);
    // Scroll intent captured by the reader's own scroll events BEFORE a render
    // changes `scroll_height`. Post-render geometry alone misclassifies a
    // reader who was pinned when a tall or batched append lands more than the
    // 120px threshold below the old viewport, and would raise the jump instead
    // of following.
    let transcript_follow_pinned = RwSignal::new(true);
    let pending_read_advance = RwSignal::new(None::<ReadAdvanceRequest>);
    Effect::new(move |prev: Option<Option<u64>>| {
        let newest = transcript.with(|rows| room_messages::newest_conversation_seq(rows));
        let open_key = rooms.open_key.get();
        // Track the access projection. For a `Live` room the durable candidate
        // is `last_confirmed_global_sequence`, which routinely lands *after*
        // the fill that pinned the transcript to the bottom; reading it
        // reactively lets that arrival re-enter this pass and queue the read
        // advance the fill itself could not compute. A re-run cannot mark a
        // scrolled-up reader read or fake hydration: it is not a first fill
        // (`prev_newest` is known), so it only queues through the `PinAndQueue`
        // arm, which requires a measured, genuinely at-bottom transcript.
        let access = rooms.access.get();
        let prev_newest = prev.flatten();
        let first_fill = prev_newest.is_none();
        let el = list_ref.get();
        let metrics = el
            .as_ref()
            .map(|el| (el.scroll_height(), el.scroll_top(), el.client_height()));
        // Untracked: the arms below write this signal, and tracking what the
        // pass writes would re-enter the pass.
        let follow_pinned = transcript_follow_pinned.get_untracked();
        match transcript_pass_action(newest, prev_newest, el.is_some(), follow_pinned) {
            TranscriptPassAction::Reset => {
                // Generation reset / room switch: nothing below.
                transcript_follow_pinned.set(true);
                new_below.set(false);
                pending_read_advance.set(None);
            }
            TranscriptPassAction::PinAndQueue => {
                transcript_follow_pinned.set(true);
                let (scroll_height, _, client_height) = metrics.unwrap_or_default();
                if let Some(el) = el.clone() {
                    request_animation_frame(move || el.set_scroll_top(el.scroll_height()));
                }
                new_below.set(false);
                let request = rooms.transcript.with_untracked(|rows| {
                    read_advance_request(
                        open_key.as_deref(),
                        rooms.generation_snapshot(),
                        // A scrollable first fill defers to the `scroll` event the
                        // pin above produces; a transcript that fits its measured
                        // viewport never fires one and marks read here instead.
                        transcript_read_hydrated(first_fill, scroll_height, client_height),
                        follow_pinned,
                        rooms.open_room.with(Option::is_some),
                        rows,
                        access.as_ref(),
                    )
                });
                pending_read_advance.set(request);
            }
            TranscriptPassAction::RaiseJump => {
                new_below.set(true);
                pending_read_advance.set(None);
            }
            TranscriptPassAction::Hold => {}
        }
        // Single open-none clear: this Effect already tracks `open_key`, so it
        // re-runs on close and drops any queued request in the same pass.
        if open_key.is_none() {
            pending_read_advance.set(None);
        }
        // Only a pass that measured a real viewport may consume the first-fill
        // state. An element reporting zero height was not laid out, and
        // spending the first fill on it would hand the *next* pass unearned
        // hydration (see `transcript_read_hydrated`).
        let viewport_measured = metrics.is_some_and(|(_, _, client_height)| client_height > 0);
        if viewport_measured {
            newest
        } else {
            newest.and(prev_newest)
        }
    });

    let read_back = ReadBack::new(
        rooms.older,
        list_ref,
        transcript_follow_pinned,
        move |before_insert| rooms.load_older(before_insert),
    );

    Effect::new(move |_| {
        let Some(request) = pending_read_advance.get() else {
            return;
        };
        if !rooms.room_is_current(request.generation, &request.open_room_key) {
            pending_read_advance.set(None);
            return;
        }
        let open = rooms.open_key.get();
        let ready = rooms.open_room.get().is_some();
        if ready && open.is_some() {
            rooms.mark_open_read_if_current(request.candidate_read_seq);
            pending_read_advance.set(None);
        }
    });

    // The one confirmed-at-bottom queue path, shared by the transcript
    // `scroll` handler and the jump-to-latest button. Both are already-proven
    // at-bottom intents (hydration and near-bottom are settled by the caller),
    // so the only question left is whether this target is worth publishing —
    // see `read_advance_needs_queue`. Returning early instead of writing
    // `None` also stops a candidate-less frame from clobbering a still-queued
    // request that was valid when it was built.
    let queue_bottom_read_advance = move || {
        let Some(open_room_key) = rooms.open_key.get_untracked() else {
            return;
        };
        let generation = rooms.generation_snapshot();
        let Some(candidate_read_seq) = rooms.transcript.with_untracked(|rows| {
            ready_read_target(
                true,
                true,
                rooms.open_room.with_untracked(Option::is_some),
                rows,
                rooms.access.get_untracked().as_ref(),
            )
        }) else {
            return;
        };
        let applied = applied_read_seq(
            rooms.read_summaries.with_untracked(|summaries| {
                summaries
                    .get(&open_room_key)
                    .and_then(|summary| summary.read_seq)
            }),
            rooms.open_read_cursor.get_untracked().as_ref(),
        );
        let needs_queue = pending_read_advance.with_untracked(|pending| {
            read_advance_needs_queue(
                pending.as_ref(),
                &open_room_key,
                generation,
                candidate_read_seq,
                applied,
            )
        });
        if !needs_queue {
            return;
        }
        pending_read_advance.set(Some(ReadAdvanceRequest {
            open_room_key,
            generation,
            candidate_read_seq,
        }));
    };

    Owner::on_cleanup(move || {
        stop_following();
        // Rooms is parent-owned: hiding this workspace does not dispose its
        // signals. Retire callbacks and native decisions on every exit path.
        rooms.close_room();
    });

    // A selected thread closes with its room, or when its root is not there.
    Effect::new(move |_| {
        if rooms.open_key.get().is_none() || open_thread_root.with(Option::is_none) {
            if selected_thread_root_seq.get_untracked().is_some() {
                selected_thread_root_seq.set(None);
            }
            thread_composer.set(String::new());
        }
    });

    // ── Composer: one admitted send at a time. Keep both the exact draft and
    // the normalized wire body: daemon messages are trimmed, while clearing is
    // allowed only if the operator has not edited the original draft.
    let send_in_flight = RwSignal::new(false);

    // The visible latch follows the active room. A navigation advances the
    // Rooms generation and fences the old POST result, so retire that room's
    // pending latch while its draft remains available if its outcome is unknown.
    Effect::new(move |previous: Option<(Option<RoomDraftIdentity>, u64)>| {
        let current = (
            room_draft_identity(rooms.url.get(), rooms.open_key.get()),
            rooms.generation_snapshot(),
        );
        if let Some((previous_room, previous_generation)) = previous {
            if previous_room != current.0 || previous_generation != current.1 {
                if let Some(previous_room) = previous_room.as_ref() {
                    pending_room_sends.update(|pending| {
                        retire_pending_room_send(pending, previous_room);
                    });
                }
                send_in_flight.set(current.0.as_ref().is_some_and(|identity| {
                    pending_room_sends.with_untracked(|pending| pending.contains_key(identity))
                }));
                pending_replies.set(PendingReplies::new());
            }
        }
        current
    });

    let newest_seq = move || {
        rooms
            .transcript
            .with_untracked(|rows| rows.iter().map(|row| row.seq).max().unwrap_or(0))
    };
    let do_send = move || {
        let draft = composer.get_untracked();
        let Some(sent_room) =
            room_draft_identity(rooms.url.get_untracked(), rooms.open_key.get_untracked())
        else {
            return;
        };
        if !message_send_admitted(
            send_in_flight.get_untracked(),
            thread_send_in_flight.get_untracked(),
            access_allows_writes(rooms.access.get_untracked().as_ref()),
            &draft,
        ) {
            return;
        }
        if pending_room_sends.with_untracked(|pending| pending.contains_key(&sent_room)) {
            return;
        }
        rooms.status.set(String::new());
        let sent = send_from(&sent_room.place(), draft.clone(), newest_seq());
        pending_room_sends.update(|pending| {
            pending.insert(sent_room.clone(), sent.clone());
        });
        room_drafts.update(|drafts| {
            drafts.insert(sent_room, draft);
        });
        send_in_flight.set(true);
        rooms.post_message(sent.id, sent.wire, None);
    };

    let do_send_thread_reply = move || {
        let Some(root_seq) = selected_thread_root_seq.get_untracked() else {
            return;
        };
        let draft = thread_composer.get_untracked();
        if !message_send_admitted(
            thread_send_in_flight.get_untracked(),
            send_in_flight.get_untracked(),
            access_allows_thread_writes(rooms.access.get_untracked().as_ref()),
            &draft,
        ) {
            return;
        }
        let Some(place) = open_thread_place.get_untracked() else {
            return;
        };
        rooms.status.set(String::new());
        let reply = send_from(&place, draft, newest_seq());
        pending_replies.update(|pending| {
            pending.insert(root_seq, reply.clone());
        });
        rooms.post_message(reply.id, reply.wire, Some(root_seq));
    };

    let became = move |sent: &PendingRoomSend| {
        rooms.posted.with(|posted| {
            let (id, posted) = posted.as_ref()?;
            (*id == sent.id).then_some(*posted)
        })
    };

    // What was under way when the person left the room or the page counts too: its text
    // stands in the box again, and must go once the room shows it.
    Effect::new(move |_| {
        let Some(sent_room) = active_draft_room.get() else {
            return;
        };
        let place = sent_room.place();
        let pending = pending_room_sends.with(|pending| pending.get(&sent_room).cloned());
        let is_pending = pending.is_some();
        let Some(sent) = pending.or_else(|| last_sent(&place)) else {
            return;
        };
        rooms.identity_id.track();
        let me = speaker_id(rooms);
        let access = rooms.access.get();
        let became = became(&sent);
        let arrived = became == Some(Posted::AlreadyThere)
            || rooms
                .transcript
                .with(|rows| is_there(&sent, None, rows, access.as_ref(), &me));
        if arrived {
            let mut drafts = room_drafts.get_untracked();
            let mut visible = composer.get_untracked();
            if clear_confirmed_room_draft(
                &mut drafts,
                Some(&sent_room),
                &mut visible,
                &sent_room,
                &sent.original_draft,
            ) {
                room_drafts.set(drafts);
                composer.set(visible);
            }
        } else if !is_pending {
            return;
        }
        let failed_outbox = access.is_some_and(|access| {
            let mut outbox = access.outbox.iter();
            outbox.any(|item| outbox_matches_failed_message(item, &me, &sent.wire, None))
        });
        let is_over = arrived || failed_outbox || became == Some(Posted::Refused);
        if is_over {
            forget_sent(&place);
        }
        if is_pending && (is_over || became == Some(Posted::Unknown)) {
            pending_room_sends.update(|pending| {
                pending.remove(&sent_room);
            });
            send_in_flight.set(false);
        }
    });

    // The thread may be closed by the time its reply arrives. The kept draft goes all
    // the same, or the reply would stand there again, ready to be sent twice.
    let reply_arrived = move |place: &str, root_seq: u64, reply: &PendingRoomSend| {
        let original = &reply.original_draft;
        kept::drop_sent_draft(place, original);
        if selected_thread_root_seq.get_untracked() == Some(root_seq)
            && should_clear_composer(&thread_composer.get_untracked(), original)
        {
            thread_composer.set(String::new());
        }
        forget_sent(place);
    };
    Effect::new(move |_| {
        let mut pending = pending_replies.get();
        let Some(room) = active_draft_room.get().filter(|_| !pending.is_empty()) else {
            return;
        };
        let me = speaker_id(rooms);
        let transcript = rooms.transcript.get();
        let access = rooms.access.get();
        let before = pending.len();
        pending.retain(|root_seq, reply| {
            let place = room.thread(*root_seq);
            let became = became(reply);
            if became == Some(Posted::AlreadyThere)
                || is_there(reply, Some(*root_seq), &transcript, access.as_ref(), &me)
            {
                reply_arrived(&place, *root_seq, reply);
                return false;
            }
            let failed_outbox = access.as_ref().is_some_and(|access| {
                access.outbox.iter().any(|item| {
                    outbox_matches_failed_message(item, &me, &reply.wire, Some(*root_seq))
                })
            });
            if failed_outbox || became == Some(Posted::Refused) {
                forget_sent(&place);
                return false;
            }
            became != Some(Posted::Unknown)
        });
        if pending.len() < before {
            pending_replies.set(pending);
        }
    });
    // As above, for a reply that was under way when the page or the room was left.
    Effect::new(move |_| {
        let (Some(root_seq), Some(place)) =
            (selected_thread_root_seq.get(), open_thread_place.get())
        else {
            return;
        };
        if pending_replies.with(|pending| pending.contains_key(&root_seq)) {
            return;
        }
        let Some(reply) = last_sent(&place) else {
            return;
        };
        rooms.identity_id.track();
        let me = speaker_id(rooms);
        let arrived = open_thread.with(|rows| is_there(&reply, Some(root_seq), rows, None, &me));
        if arrived {
            reply_arrived(&place, root_seq, &reply);
        }
    });

    // What the center header shows of the room. The message list is built under
    // it, so a roster or access change that leaves these alone must not rebuild
    // the list and lose the reader's place.
    let center_head = Memo::new(move |_| {
        rooms.open_room.with(|room| {
            let room = room.as_ref()?;
            Some((
                room.name.clone(),
                room.workspace_root.clone(),
                rooms.joined_open(),
            ))
        })
    });

    let on_send = Callback::new(move |()| do_send());
    let on_send_thread_reply = Callback::new(move |()| do_send_thread_reply());

    view! {
        <div
            class="rooms-workspace"
            class:rooms-workspace--selecting=move || rooms.open_key.get().is_none()
                && rooms.pending_invite.get().is_none()
            class:rooms-workspace--viewing=move || rooms.open_room.get().is_some()
                && rooms.pending_invite.get().is_none()
            role="region"
            aria-label="Rooms workspace"
            on:keydown=move |ev| {
                if ev.key() != "Escape" {
                    return;
                }
                if right_rail_escape(
                    right_open(),
                    ev.default_prevented(),
                ) {
                    ev.prevent_default();
                    close_right();
                    return;
                }
                let action = compact_escape_action(
                    rooms_layout_is_compact(),
                    show_left_rail.get_untracked(),
                    ev.default_prevented(),
                );
                if action == Some(CompactEscapeAction::CloseDrawer) {
                    ev.prevent_default();
                    show_left_rail.set(false);
                    if let Some(toggle) = mobile_toggle_ref.get() {
                        let _ = toggle.focus();
                    }
                }
            }
        >

            // ═══ COMPACT NAV — narrow-screen room selector ════════════
            // Fallback navigation while loading or confirming an invite.
            // A loaded conversation uses its own header and Back action;
            // an unselected compact workspace shows the full room list.
            <div class="rooms-workspace__mobile-nav">
                <button
                    class="rooms-workspace__mobile-nav-toggle"
                    type="button"
                    node_ref=mobile_toggle_ref
                    aria-label="Toggle room list"
                    aria-controls="rooms-workspace-room-list"
                    aria-expanded=move || show_left_rail.get().to_string()
                    on:click=move |_| show_left_rail.update(|v| *v = toggle_drawer(*v))
                >
                    <svg viewBox="0 0 16 16" width="16" height="16"
                        fill="none" stroke="currentColor" stroke-width="1.5"
                        stroke-linecap="round">
                        <path d="M2 4h12M2 8h12M2 12h12"/>
                    </svg>
                </button>
                <span class="rooms-workspace__mobile-nav-title">
                    {move || rooms.open_key.get()
                        .and_then(|_k| rooms.open_room.get().map(|r| r.name))
                        .unwrap_or_else(|| "Rooms".into())
                    }
                </span>
            </div>

            // ═══ LEFT RAIL — room list ═══════════════════════════════════
            // Backdrop closes the drawer on narrow screens (tapping outside).
            {move || {
                if show_left_rail.get() {
                    view! {
                        <div
                            class="rooms-workspace__left-backdrop"
                            aria-hidden="true"
                            on:click=move |_| {
                                show_left_rail.set(false);
                                if let Some(toggle) = mobile_toggle_ref.get() {
                                    let _ = toggle.focus();
                                }
                            }
                        ></div>
                    }.into_any()
                } else {
                    ().into_any()
                }
            }}
            <RoomListRail
                rooms=rooms
                projects=projects
                show_left_rail=show_left_rail
                on_close=on_close
            />

            // ═══ CENTER RAIL — header + transcript + composer ═══════════
            <div class="rooms-workspace__center">
                <PendingInviteBanner rooms=rooms />
                // Armed only by the overflow's `Close room…` item; empty
                // otherwise. Outside the header closure so a roster write
                // cannot unmount a close in flight.
                <crate::room_close::RoomCloseDialog rooms=rooms state=close_control />
                // The real file control, outside the header closure for the
                // same reason: a roster write must not unmount the input a
                // picker is about to report to.
                <AttachmentInput rooms=rooms state=attachments />
                {move || {
                    match center_head.get() {
                        None => {
                            // Keep an idle canvas quiet, but never hide the
                            // selected room's loading or failure status.
                            view! {
                                <div class="rooms-workspace__join">
                                    <Show when=move || rooms.open_key.get().is_some()>
                                        <p class="rooms-workspace__join-desc" role="status">
                                            {move || rooms.status.get()}
                                        </p>
                                    </Show>
                                </div>
                            }.into_any()
                        }
                        Some((room_name, workspace_root, joined)) => {
                            view! {
                                // Header
                                <div class="rooms-workspace__center-head">
                                    <button
                                        class="rooms-workspace__center-back"
                                        type="button"
                                        title="Back to room list"
                                        aria-label="Back to room list"
                                        on:click=move |_| {
                                            rooms.close_room();
                                            crate::room_close::focus_room_list();
                                        }
                                    >
                                        <svg viewBox="0 0 16 16" width="14" height="14"
                                            fill="none" stroke="currentColor" stroke-width="1.6"
                                            stroke-linecap="round">
                                            <path d="M10 3L5 8l5 5"/>
                                        </svg>
                                    </button>
                                    <span class="rooms-workspace__center-hash">"#"</span>
                                    <h1 class="rooms-workspace__center-title">
                                        {room_name}
                                    </h1>
                                    {workspace_root.map(|root| view! {
                                        <span
                                            class="rooms-workspace__center-workspace"
                                            title=root.clone()
                                        >
                                            {room_list::root_basename(&root).to_string()}
                                        </span>
                                    })}
                                    <div class="rooms-workspace__center-actions">
                                        {move || (!joined && rooms.device.offers(Feature::ManageRooms)).then(|| view! {
                                            <button
                                                class="rooms-workspace__join-btn"
                                                type="button"
                                                on:click=move |_| rooms.join_open()
                                            >
                                                "Join room"
                                            </button>
                                        })}
                                        // Members pill (design §7): the one
                                        // always-present door to the room
                                        // details drawer at every width.
                                        <button
                                            class="rooms-workspace__members-chip"
                                            class:is-on=move || members_open.get()
                                            type="button"
                                            aria-label="Room details"
                                            title="Room details"
                                            aria-controls="rooms-workspace-details"
                                            aria-expanded=move || members_open.get().to_string()
                                            on:click=move |ev| {
                                                if members_open.get_untracked() {
                                                    close_right();
                                                } else {
                                                    remember_right_focus(ev.current_target());
                                                    search_open.set(false);
                                                    files_open.set(false);
                                                    selected_thread_root_seq.set(None);
                                                    show_left_rail.set(false);
                                                    members_open.set(true);
                                                }
                                            }
                                        >
                                            <crate::icons::Groups />
                                            {move || {
                                                members_pill_count(
                                                    rooms.open_room.get().as_ref(),
                                                    rooms.access.get().as_ref(),
                                                )
                                                .map(|count| view! {
                                                    <span class="rooms-workspace__members-chip-count">
                                                        {count.to_string()}
                                                    </span>
                                                })
                                            }}
                                        </button>
                                        <button
                                            class="rooms-workspace__center-search"
                                            class:is-on=move || search_open.get()
                                            type="button"
                                            aria-label="Search"
                                            aria-pressed=move || search_open.get().to_string()
                                            on:click=move |ev| {
                                                if search_open.get_untracked() {
                                                    close_right();
                                                } else {
                                                    remember_right_focus(ev.current_target());
                                                    members_open.set(false);
                                                    files_open.set(false);
                                                    selected_thread_root_seq.set(None);
                                                    show_left_rail.set(false);
                                                    search_open.set(true);
                                                }
                                            }
                                        >
                                            <crate::icons::Search />
                                        </button>
                                        <crate::room_overflow::RoomOverflow
                                            rooms=rooms
                                            joined=joined
                                            trigger_ref=overflow_ref
                                            close=close_control
                                            on_members=Callback::new(move |()| {
                                                // The menu item is removed on selection; return
                                                // to the persistent Room options trigger instead.
                                                right_return_focus.set_value(send_wrapper::SendWrapper::new(None));
                                                selected_thread_root_seq.set(None);
                                                search_open.set(false);
                                                files_open.set(false);
                                                show_left_rail.set(false);
                                                members_open.set(true);
                                            })
                                            on_files=Callback::new(move |()| {
                                                // Same return-focus rule as Members: the
                                                // menu item is gone, so Escape lands on
                                                // the persistent Room options trigger.
                                                right_return_focus.set_value(send_wrapper::SendWrapper::new(None));
                                                selected_thread_root_seq.set(None);
                                                search_open.set(false);
                                                members_open.set(false);
                                                show_left_rail.set(false);
                                                files_open.set(true);
                                            })
                                        />
                                    </div>
                                </div>

                                // Access status banner (Connecting, Recovering, Revoked)
                                <AccessStateBanner rooms=rooms />

                                // Explicit invite result. Codes appear only
                                // after an owner asks to share and are copied
                                // as an ocean:// link for the installed app.
                                <InviteResult
                                    rooms=rooms
                                    copied_invite_link=copied_invite_link
                                    invite_copy_error=invite_copy_error
                                />

                                // Transcript + empty state
                                // role=log: AT treats the timeline as a
                                // polite live region — new messages are
                                // announced without stealing focus.
                                <div
                                    class="rooms-workspace__transcript"
                                    role="log"
                                    aria-label="Messages"
                                    node_ref=list_ref
                                    on:scroll=move |_| {
                                        if let Some(el) = list_ref.get() {
                                            let at_bottom = transcript_is_near_bottom(
                                                el.scroll_height(),
                                                el.scroll_top(),
                                                el.client_height(),
                                                120,
                                            );
                                            transcript_follow_pinned.set(at_bottom);
                                            if at_bottom {
                                                new_below.set(false);
                                                queue_bottom_read_advance();
                                            }
                                            read_back.if_near_top();
                                        }
                                    }
                                >
                                    {read_back.button()}
                                    <For
                                        // Pair each root with its predecessor so
                                        // density decisions (grouping, gap headers,
                                        // day separators) are derived per row, and
                                        // key it by both: rows read back give the
                                        // first loaded one a predecessor, which is
                                        // the only row that has to be rebuilt.
                                        each=move || roots.with(|roots| {
                                            std::iter::once(None)
                                                .chain(roots.iter().cloned().map(Some))
                                                .zip(roots.iter().cloned())
                                                .collect::<Vec<_>>()
                                        })
                                        key=|(prev, m): &(Option<RoomMessage>, RoomMessage)| {
                                            (prev.as_ref().map(|prev| prev.seq), m.seq)
                                        }
                                        children=move |(prev, m): (Option<RoomMessage>, RoomMessage)| {
                                            let is_system = room_messages::is_compact_system_row(&m);
                                            let full_ts = m.created_at.clone();
                                            let root_seq = m.seq;
                                            let day_label = room_messages::day_separator_label(prev.as_ref(), &m)
                                                .map(|d| room_messages::humanize_day_label(&d, &today_day_key()));
                                            // A long silence gets a time header —
                                            // unless a day separator already marks
                                            // this row (no double dividers).
                                            let gap_label = (day_label.is_none()
                                                && prev
                                                    .as_ref()
                                                    .map(|p| room_messages::needs_gap_header(p, &m))
                                                    .unwrap_or(false))
                                            .then(|| canonical_wire_clock_time(&full_ts));
                                            let grouped = prev
                                                .as_ref()
                                                .map(|p| room_messages::is_grouped(p, &m))
                                                .unwrap_or(false);
                                            view! {
                                                // "New messages" line at the reader's
                                                // left-off point, above the day/gap
                                                // headers so it bounds what follows.
                                                {move || {
                                                    (first_unread_seq.get() == Some(root_seq)).then(|| view! {
                                                        <div
                                                            class="rooms-workspace__unread-divider"
                                                            role="separator"
                                                            aria-label="New messages"
                                                        >
                                                            "New"
                                                        </div>
                                                    })
                                                }}
                                                {day_label.map(|d| view! {
                                                    <div class="rooms-workspace__day-separator" data-day="true">{d}</div>
                                                })}
                                                {gap_label.map(|g| view! {
                                                    <div class="rooms-workspace__day-separator" data-gap="true">{g}</div>
                                                })}
                                                <div
                                                    class="rooms-workspace__msg"
                                                    class:rooms-workspace__msg--system=is_system
                                                    class:rooms-workspace__msg--grouped=grouped
                                                >
                                                    <div class=if is_system {
                                                        "rooms-workspace__msg-avatar".to_string()
                                                    } else {
                                                        format!(
                                                            "rooms-workspace__msg-avatar {}",
                                                            avatar_identity_class(&m.author_id)
                                                        )
                                                    }>
                                                        {if is_system {
                                                            view! { <crate::icons::Waves /> }.into_any()
                                                        } else {
                                                            { let id = m.author_id.clone(); move || crate::rooms::name_initials(&author_name(rooms, &id)) }.into_any()
                                                        }}
                                                    </div>
                                                    <div class="rooms-workspace__msg-body">
                                                        <div class="rooms-workspace__msg-author">
                                                            <span class="rooms-workspace__msg-name">
                                                                { let id = m.author_id.clone(); move || author_name(rooms, &id) }
                                                            </span>
                                                            {author_kind_badge(m.author_kind, is_system).map(|label| view! {
                                                                <span class="rooms-workspace__msg-kind">{label}</span>
                                                            })}
                                                            <time
                                                                class="rooms-workspace__msg-time"
                                                                datetime=full_ts.clone()
                                                                aria-label=full_ts.clone()
                                                                title=full_ts.clone()
                                                            >
                                                                {canonical_wire_clock_time(&full_ts)}
                                                            </time>
                                                        </div>
                                                        <div class="rooms-workspace__msg-text">
                                                            {crate::room_markdown::body_view(room_messages::conversation_body(&m), member_ids)}
                                                        </div>
                                                        {move || {
                                                            let has_replies = move || {
                                                                reply_counts.with(|counts| counts.contains_key(&root_seq))
                                                            };
                                                            let can_open = rooms.device.offers(Feature::Sending) || has_replies();
                                                            if should_show_thread_button(&m) && can_open {
                                                                let reply_count = move || {
                                                                    reply_counts.with(|counts| counts.get(&root_seq).copied().unwrap_or(0))
                                                                };
                                                                let thread_label = move || {
                                                                    let count = reply_count();
                                                                    if count > 0 {
                                                                        format!("{count} {}", if count == 1 { "reply" } else { "replies" })
                                                                    } else {
                                                                        "Reply".to_string()
                                                                    }
                                                                };
                                                                // Hover/focus action rail. ONLY real actions live
                                                                // here (reply-in-thread today); persistent when the
                                                                // thread has replies or is open, so truthful state
                                                                // never hides. Reveal is CSS (hover/focus-within,
                                                                // always-on for no-hover pointers).
                                                                view! {
                                                                    <div
                                                                        class="rooms-workspace__action-rail"
                                                                        class:rooms-workspace__action-rail--persistent=move || {
                                                                            reply_count() > 0
                                                                                || selected_thread_root_seq.get() == Some(root_seq)
                                                                        }
                                                                    >
                                                                    <button
                                                                        class="rooms-workspace__thread-toggle"
                                                                        class:rooms-workspace__thread-toggle--active=move || {
                                                                            selected_thread_root_seq.get() == Some(root_seq)
                                                                        }
                                                                        type="button"
                                                                        aria-label=move || {
                                                                            if is_thread_open(selected_thread_root_seq.get(), root_seq) {
                                                                                format!("Close thread for message {}", root_seq)
                                                                            } else {
                                                                                format!("Open thread for message {}", root_seq)
                                                                            }
                                                                        }
                                                                        aria-pressed=move || {
                                                                            is_thread_open(selected_thread_root_seq.get(), root_seq)
                                                                                .to_string()
                                                                        }
                                                                        on:click=move |ev| {
                                                                            remember_right_focus(ev.current_target());
                                                                            members_open.set(false);
                                                                            search_open.set(false);
                                                                            files_open.set(false);
                                                                            selected_thread_root_seq.update(|selected| {
                                                                                *selected = if *selected == Some(root_seq) {
                                                                                    None
                                                                                } else {
                                                                                    Some(root_seq)
                                                                                };
                                                                            });
                                                                        }
                                                                    >
                                                                        {move || thread_label()}
                                                                    </button>
                                                                    <InvokeMenu rooms=rooms message=m.clone() />
                                                                    </div>
                                                                }.into_any()
                                                            } else {
                                                                ().into_any()
                                                            }
                                                        }}
                                                        // Team-platform P3: live agent work cards for turns
                                                        // this message convened.
                                                        <For
                                                            each=move || rooms.runs.with(|runs| crate::rooms::run_ids_for_root(runs, root_seq))
                                                            key=|id: &String| id.clone()
                                                            children=move |id: String| view! {
                                                                <crate::room_work_card::RoomWorkCard
                                                                    run_id=id
                                                                    rooms=rooms
                                                                    daemon=daemon_sv
                                                                />
                                                            }
                                                        />
                                                    </div>
                                                </div>
                                            }
                                        }
                                    />
                                    {move || {
                                        if show_transcript_empty(
                                            rooms.transcript_tail_is_live(),
                                            roots.with(Vec::is_empty),
                                            rooms.older.get(),
                                        ) {
                                            view! {
                                                <div class="rooms-workspace__empty">
                                                    {move || rooms.open_room.get().map(|r| format!("#{}", r.name))}
                                                </div>
                                            }.into_any()
                                        } else {
                                            ().into_any()
                                        }
                                    }}
                                </div>

                                // Jump affordance for appends missed while
                                // scrolled up. Scroll-state UX only — never
                                // read-cursor "unread" semantics.
                                {move || new_below.get().then(|| view! {
                                    <button
                                        type="button"
                                        class="rooms-workspace__jump-new"
                                        on:click=move |_| {
                                            if let Some(el) = list_ref.get() {
                                                el.set_scroll_top(el.scroll_height());
                                            }
                                            transcript_follow_pinned.set(true);
                                            new_below.set(false);
                                            queue_bottom_read_advance();
                                        }
                                    >
                                        "\u{2193} New messages"
                                    </button>
                                })}

                                // Federation outbox is explicitly outside the
                                // confirmed transcript. Pending items are
                                // informational; only failed items can retry.
                                <OutboxPanel rooms=rooms />

                                <crate::room_attention::WorkingIndicator rooms=rooms />
                                {move || rooms.device.is_on().then(|| view! {
                                    <crate::approvals::RoomApprovals daemon=daemon_sv.get_value() rooms=rooms />
                                })}
                                // Composer + status line
                                // The attach control takes the local-store
                                // gate, not the composer's: an upload lands
                                // in this daemon's store and is never
                                // enqueued for a peer.
                                <ChannelComposer
                                    rooms=rooms
                                    composer=composer
                                    send_in_flight=send_in_flight
                                    mention=mention
                                    on_send=on_send
                                    attachments=attachments
                                    attach_allowed=Signal::derive(move || {
                                        local_store_write_gate(rooms.access.get().as_ref())
                                    })
                                />
                            }.into_any()
                        }
                    }
                }}
            </div>

            // ═══ ROOM DETAILS DRAWER — members / files / search / thread ═══
            // One slide-over at every width (design §5); closed by default.
            // The thread panel alone docks inline at or above 1280px (§7),
            // which the `--thread` modifier lets the stylesheet express.
            <div
                id="rooms-workspace-details"
                class="rooms-workspace__right"
                class:rooms-workspace__right--open=right_open
                class:rooms-workspace__right--thread=move || selected_thread_root_seq.get().is_some()
                role="complementary"
                aria-label="Room details"
                aria-hidden=move || (!right_open()).to_string()
            >
                <div class="rooms-workspace__right-head">
                    <h3 class="rooms-workspace__right-title">
                        {move || if selected_thread_root_seq.get().is_some() {
                            "Thread"
                        } else if search_open.get() {
                            "Search"
                        } else if files_open.get() {
                            "Files"
                        } else {
                            "Room details"
                        }}
                    </h3>
                    <Show when=right_open>
                        <button
                            class="rooms-workspace__right-close"
                            node_ref=right_close_ref
                            type="button"
                            aria-label=move || if selected_thread_root_seq.get().is_some() {
                                "Close thread"
                            } else if search_open.get() {
                                "Close search"
                            } else if files_open.get() {
                                "Close files"
                            } else {
                                "Close room details"
                            }
                            on:click=move |_| close_right()
                        >
                            <svg viewBox="0 0 16 16" width="14" height="14"
                                fill="none" stroke="currentColor" stroke-width="1.6"
                                stroke-linecap="round">
                                <path d="M3 3l10 10M13 3L3 13"/>
                            </svg>
                        </button>
                    </Show>
                </div>

                <ConsentSheet rooms=rooms />
                <div class="rooms-workspace__right-list">
                    {move || {
                        if let Some(root) = open_thread_root.get() {
                            view! {
                                <ThreadPanel
                                    rooms=rooms
                                    root=root
                                    thread=open_thread
                                    member_ids=member_ids
                                    thread_composer=thread_composer
                                    thread_send_in_flight=thread_send_in_flight
                                    mention=thread_mention
                                    on_send=on_send_thread_reply
                                />
                            }.into_any()
                        } else if search_open.get() {
                            view! {
                                <crate::room_attention::RoomSearchPanel
                                    rooms=rooms
                                    on_pick=Callback::new(move |root: u64| queue_search_thread(rooms, root))
                                />
                            }.into_any()
                        } else if files_open.get() {
                            // Room context files. The panel takes the
                            // local-store gate like the composer's paperclip:
                            // the write lands on this host and no outbox row
                            // is minted anywhere on its path.
                            view! {
                                <FilesPanel
                                    rooms=rooms
                                    state=attachments
                                    writes_allowed=Signal::derive(move || {
                                        local_store_write_gate(rooms.access.get().as_ref())
                                    })
                                />
                            }.into_any()
                        } else {
                            // Room details: the roster, what the room keeps
                            // for its agents, then the room's default folder (design §5.2) with its Bind /
                            // Unbind through the daemon PATCH. Sections, not
                            // tabs, until `inspect` lands (S6/S7).
                            view! {
                                <div class="rooms-workspace__right-section-title">"Members"</div>
                                <MembersPanel rooms=rooms />
                                <NotesSection rooms=rooms />
                                <DefaultFolderSection rooms=rooms projects=projects />
                            }.into_any()
                        }
                    }}
                </div>

            </div>
            // Scrim behind the open drawer: a tap outside closes it the way
            // Escape does. Follows the drawer in the DOM so the stylesheet can
            // hide it while the thread panel is docked inline.
            {move || right_open().then(|| view! {
                <div
                    class="rooms-workspace__right-scrim"
                    aria-hidden="true"
                    on:click=move |_| close_right()
                ></div>
            })}
        </div>
    }
}

// ── Tests ─────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_pick_waits_for_root_hydration_and_retires_on_room_reset() {
        let owner = Owner::new();
        owner.set();
        let rooms = Rooms::for_test("https://first.example");
        rooms.open_key.set(Some("room".into()));
        rooms.open_room.set(Some(
            serde_json::from_str(r#"{"id":"room","name":"Room","participants":[]}"#).unwrap(),
        ));
        queue_search_thread(rooms, 1001);
        assert_eq!(rooms.take_pending_thread_focus(), None);
        assert!(rooms.focus_thread.get_untracked().is_some());
        rooms
            .transcript
            .set(vec![test_support::test_msg(1001, "root", None)]);
        assert_eq!(rooms.take_pending_thread_focus(), Some(1001));
        assert_eq!(rooms.focus_thread.get_untracked(), None);
        queue_search_thread(rooms, 1002);
        rooms.close_room();
        assert_eq!(rooms.take_pending_thread_focus(), None);
        assert_eq!(rooms.focus_thread.get_untracked(), None);
    }

    #[test]
    fn right_rail_escape_closes_explicit_panels_and_respects_nested_handlers() {
        assert!(right_rail_escape(true, false));
        assert!(!right_rail_escape(true, true));
        assert!(!right_rail_escape(false, false));
    }

    #[test]
    fn drawer_opens_when_closed() {
        assert!(toggle_drawer(false));
    }

    #[test]
    fn drawer_closes_when_open() {
        assert!(!toggle_drawer(true));
    }

    #[test]
    fn drawer_toggle_is_idempotent() {
        // Two toggles = identity — the drawer returns to its previous
        // state, which is the contract for a compact-nav hamburger.
        assert!(!toggle_drawer(toggle_drawer(false)));
        assert!(toggle_drawer(toggle_drawer(true)));
    }

    #[test]
    fn compact_escape_closes_an_open_unhandled_drawer() {
        assert_eq!(
            compact_escape_action(true, true, false),
            Some(CompactEscapeAction::CloseDrawer)
        );
    }

    #[test]
    fn compact_escape_with_closed_drawer_bubbles_to_app() {
        assert_eq!(compact_escape_action(true, false, false), None);
    }

    #[test]
    fn desktop_escape_is_a_rooms_workspace_no_op() {
        assert_eq!(compact_escape_action(false, true, false), None);
    }

    #[test]
    fn already_handled_escape_does_not_also_close_drawer() {
        assert_eq!(compact_escape_action(true, true, true), None);
    }

    fn strip_css_comments(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(open) = rest.find("/*") {
            out.push_str(&rest[..open]);
            if let Some(close) = rest[open + 2..].find("*/") {
                rest = &rest[open + 2 + close + 2..];
            } else {
                break;
            }
        }
        out.push_str(rest);
        out
    }

    /// Brace-matched bodies for media rules with the requested prelude.
    fn css_media_blocks(css: &str, needle: &str) -> Vec<String> {
        let css = strip_css_comments(css);
        let bytes = css.as_bytes();
        let mut blocks = Vec::new();
        let mut from = 0usize;
        while let Some(relative) = css[from..].find(needle) {
            let at = from + relative;
            let Some(open_relative) = css[at..].find('{') else {
                break;
            };
            let open = at + open_relative;
            let mut depth = 0usize;
            let mut end = None;
            for (index, byte) in bytes.iter().enumerate().skip(open) {
                match byte {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else {
                break;
            };
            blocks.push(css[open + 1..end].to_string());
            from = end + 1;
        }
        blocks
    }

    fn css_without_whitespace(css: &str) -> String {
        css.chars().filter(|char| !char.is_whitespace()).collect()
    }

    /// Design §5: no permanent right rail. The details drawer is one fixed
    /// slide-over at every width (closed by default, `--open` slides it in),
    /// a full-screen sheet at or below 650px, and the thread panel alone
    /// docks inline at or above 1280px (§7). The old 901-1080 rail gap and
    /// the docked-members breakpoints are gone.
    #[test]
    fn details_drawer_css_is_a_slide_over_at_every_width() {
        let css = include_str!("../../../../styles/rooms-workspace.css");
        let normalized = css_without_whitespace(&strip_css_comments(css));
        // The canonical (Layout & depth) rule is the one that fixes the
        // drawer; the base and compact rules share its selector.
        let drawer = normalized
            .match_indices(".rooms-workspace__right{")
            .map(|(at, _)| &normalized[at..at + normalized[at..].find('}').unwrap()])
            .find(|body| body.contains("position:fixed;"))
            .expect("canonical drawer rule");
        assert!(drawer.contains("transform:translateX(100%);"), "{drawer}");
        assert!(drawer.contains("visibility:hidden;"), "{drawer}");
        assert!(drawer.contains("width:min(380px,100vw);"), "{drawer}");
        assert!(drawer.contains("box-shadow:var(--shadow-lg);"), "{drawer}");
        assert!(drawer.contains("border-left:none;"), "{drawer}");
        assert!(
            normalized.contains(".rooms-workspace__right--open{transform:none;visibility:visible;")
        );
        assert!(normalized.contains(".rooms-workspace__right-scrim{position:fixed;inset:0;"));
        let compact = css_media_blocks(css, "@media (max-width: 650px)");
        assert!(compact.iter().any(|body| {
            css_without_whitespace(body).contains(".rooms-workspace__right{width:100vw;}")
        }));
        let wide = css_media_blocks(css, "@media (min-width: 1280px)");
        assert!(wide.iter().any(|body| {
            css_without_whitespace(body).contains(
                ".rooms-workspace__right--open.rooms-workspace__right--thread{position:static;",
            )
        }));
        assert!(!css.contains("(max-width: 1080px)"));
        assert!(!css.contains("(min-width: 901px)"));
    }

    #[test]
    fn compact_nav_visibility_override_follows_its_hidden_base_rule() {
        let css = include_str!("../../../../styles/rooms-workspace.css");
        let stripped = strip_css_comments(css);
        let compact_blocks = css_media_blocks(&stripped, "@media (max-width: 650px)");
        let has_compact_override = compact_blocks.iter().any(|body| {
            css_without_whitespace(body).contains(".rooms-workspace__mobile-nav{display:flex;")
        });
        assert!(
            has_compact_override,
            "compact media body must make the Rooms mobile nav visible"
        );

        let normalized = css_without_whitespace(&stripped);
        let hidden = normalized
            .find(".rooms-workspace__mobile-nav{display:none;")
            .expect("compact nav needs a hidden desktop base rule");
        let visible = normalized
            .rfind(".rooms-workspace__mobile-nav{display:flex;")
            .expect("compact nav needs a compact visibility override");
        assert!(
            hidden < visible,
            "compact override must follow the base rule"
        );
    }
}
