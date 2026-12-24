//! `desktop_*` and `phone_*` tools: an agent's whole computer and its phone.
//!
//! The browser tools drive Chromium over CDP. These tools drive the box
//! itself through the pool's action endpoints (see
//! [`crate::tools::browser::remote`]'s `devices` module): the mouse, keyboard
//! and screen of the session's desktop box, and a phone that is leased the
//! first time a `phone_*` tool runs. They are plain HTTP, need no Chromium
//! code and work in every build.
//!
//! They exist only with the remote browser backend (the local backend has no
//! box) and only for a turn that belongs to a session, because the box is the
//! session's. The pool owns the action allow-list: a tool passes its
//! arguments through and the schemas here only help the model build a valid
//! call. Tools that change a box are refused while the operator has taken
//! that box over; looking (screenshots, listings) still works.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use ocean_protocol::Content;
use serde_json::{json, Value};

use crate::agent_loop::MAX_TOOL_RESULT_IMAGE_BYTES;
use crate::capability::{CapabilityProvider, ProviderHealth, SessionContext, SharedTool};
use crate::tools::browser::{BoxKind, BrowserProvider, DeviceReply, RemoteBrowserPool};
use crate::types::{AgentTool, AgentToolResult, Concurrency};

/// How often idle device boxes are given back and ending leases renewed.
const MAINTENANCE_TICK: Duration = Duration::from_secs(20);

/// Largest decoded screenshot worth converting: 16 megapixels with alpha.
const MAX_PICTURE_BYTES: usize = 64 * 1024 * 1024;

/// How a tool's answer is shown to the model.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// `"ok"` for a `null` result, otherwise the result as JSON (a string
    /// result, such as a UI dump, is given as it is).
    Plain,
    /// A list result wrapped as `{"packages": [...]}`.
    Packages,
    /// A picture: the pool's PNG, or a JPEG when the PNG is too big.
    Image,
}

struct Spec {
    name: &'static str,
    kind: BoxKind,
    /// The pool's action name.
    action: &'static str,
    description: &'static str,
    mutates: bool,
    shape: Shape,
    schema: fn() -> Value,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn no_parameters() -> Value {
    object(json!({}), &[])
}

fn pixel(what: &str) -> Value {
    json!({ "type": "integer", "minimum": 0, "description": what })
}

const DESKTOP_KEYS: &str = "A key name, optionally with modifiers joined by +, for example \
    enter, ctrl+c, ctrl+shift+t, alt+f4. Modifiers: ctrl, alt, shift, super. Keys: a-z, 0-9, \
    f1-f12, enter, tab, escape, backspace, delete, insert, home, end, page_up, page_down, up, \
    down, left, right, space, minus, equal, comma, period, slash, backslash, semicolon, \
    apostrophe, grave, bracket_left, bracket_right.";

const PHONE_KEYS: [&str; 19] = [
    "home",
    "back",
    "enter",
    "recents",
    "power",
    "wakeup",
    "delete",
    "forward_delete",
    "tab",
    "space",
    "escape",
    "menu",
    "search",
    "up",
    "down",
    "left",
    "right",
    "volume_up",
    "volume_down",
];

const SPECS: &[Spec] = &[
    Spec {
        name: "desktop_screenshot",
        kind: BoxKind::Desktop,
        action: "screenshot",
        description: "Capture a picture of the whole screen of this session's computer (1280x800): every window, not only the browser page. Pair with desktop_click x/y to act on what you see.",
        mutates: false,
        shape: Shape::Image,
        schema: no_parameters,
    },
    Spec {
        name: "desktop_click",
        kind: BoxKind::Desktop,
        action: "click",
        description: "Move the mouse to x,y on this session's computer screen and click. Coordinates are screen pixels from the top-left, as in desktop_screenshot.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({
                    "x": pixel("pixels from the left edge"),
                    "y": pixel("pixels from the top edge"),
                    "button": { "type": "string", "enum": ["left", "middle", "right"], "default": "left" },
                    "count": { "type": "integer", "minimum": 1, "maximum": 3, "default": 1, "description": "2 for a double click" },
                }),
                &["x", "y"],
            )
        },
    },
    Spec {
        name: "desktop_move",
        kind: BoxKind::Desktop,
        action: "move",
        description: "Move the mouse to x,y on this session's computer screen without clicking (for hover menus and tooltips).",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "x": pixel("pixels from the left edge"), "y": pixel("pixels from the top edge") }),
                &["x", "y"],
            )
        },
    },
    Spec {
        name: "desktop_drag",
        kind: BoxKind::Desktop,
        action: "drag",
        description: "Press the left mouse button at x1,y1, drag to x2,y2 and release, on this session's computer screen.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({
                    "x1": pixel("start, pixels from the left edge"),
                    "y1": pixel("start, pixels from the top edge"),
                    "x2": pixel("end, pixels from the left edge"),
                    "y2": pixel("end, pixels from the top edge"),
                }),
                &["x1", "y1", "x2", "y2"],
            )
        },
    },
    Spec {
        name: "desktop_type",
        kind: BoxKind::Desktop,
        action: "type",
        description: "Type text with the keyboard into whatever has focus on this session's computer. Unicode is supported; a newline presses Enter. Click the field first.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "text": { "type": "string", "minLength": 1, "maxLength": 2000 } }),
                &["text"],
            )
        },
    },
    Spec {
        name: "desktop_key",
        kind: BoxKind::Desktop,
        action: "key",
        description: "Press one key or key combination on this session's computer.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "key": { "type": "string", "description": DESKTOP_KEYS } }),
                &["key"],
            )
        },
    },
    Spec {
        name: "desktop_scroll",
        kind: BoxKind::Desktop,
        action: "scroll",
        description: "Scroll the mouse wheel at x,y on this session's computer screen.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({
                    "x": pixel("pixels from the left edge"),
                    "y": pixel("pixels from the top edge"),
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "amount": { "type": "integer", "minimum": 1, "maximum": 20, "default": 3, "description": "wheel clicks" },
                }),
                &["x", "y", "direction"],
            )
        },
    },
    Spec {
        name: "phone_screenshot",
        kind: BoxKind::Phone,
        action: "screenshot",
        description: "Capture a picture of this session's Android phone screen. The phone is started the first time a phone tool is used, which can take a couple of minutes.",
        mutates: false,
        shape: Shape::Image,
        schema: no_parameters,
    },
    Spec {
        name: "phone_screen_size",
        kind: BoxKind::Phone,
        action: "screen_size",
        description: "The phone screen's width and height in pixels; tap and swipe coordinates must be inside it.",
        mutates: false,
        shape: Shape::Plain,
        schema: no_parameters,
    },
    Spec {
        name: "phone_tap",
        kind: BoxKind::Phone,
        action: "tap",
        description: "Tap the phone screen at x,y (pixels from the top-left, as in phone_screenshot).",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "x": pixel("pixels from the left edge"), "y": pixel("pixels from the top edge") }),
                &["x", "y"],
            )
        },
    },
    Spec {
        name: "phone_swipe",
        kind: BoxKind::Phone,
        action: "swipe",
        description: "Swipe on the phone screen from x1,y1 to x2,y2. Use it to scroll.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({
                    "x1": pixel("start, pixels from the left edge"),
                    "y1": pixel("start, pixels from the top edge"),
                    "x2": pixel("end, pixels from the left edge"),
                    "y2": pixel("end, pixels from the top edge"),
                    "duration_ms": { "type": "integer", "minimum": 0, "maximum": 10000, "default": 300 },
                }),
                &["x1", "y1", "x2", "y2"],
            )
        },
    },
    Spec {
        name: "phone_type",
        kind: BoxKind::Phone,
        action: "type",
        description: "Type text into the focused field on the phone. Tap the field first. Use phone_key for Enter.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "text": { "type": "string", "minLength": 1, "maxLength": 1000 } }),
                &["text"],
            )
        },
    },
    Spec {
        name: "phone_key",
        kind: BoxKind::Phone,
        action: "key",
        description: "Press one phone key, such as home, back or enter.",
        mutates: true,
        shape: Shape::Plain,
        schema: || object(json!({ "key": { "type": "string", "enum": PHONE_KEYS } }), &["key"]),
    },
    Spec {
        name: "phone_open_url",
        kind: BoxKind::Phone,
        action: "open_url",
        description: "Open an http or https URL on the phone in the app that handles it.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "url": { "type": "string", "pattern": "^https?://", "maxLength": 2048 } }),
                &["url"],
            )
        },
    },
    Spec {
        name: "phone_launch",
        kind: BoxKind::Phone,
        action: "launch",
        description: "Open an installed app on the phone by its package name, for example com.android.settings.",
        mutates: true,
        shape: Shape::Plain,
        schema: || {
            object(
                json!({ "package": {
                    "type": "string",
                    "pattern": "^[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)+$",
                } }),
                &["package"],
            )
        },
    },
    Spec {
        name: "phone_install_apk",
        kind: BoxKind::Phone,
        action: "install_apk",
        description: "Install an APK on the phone. `path` must be an .apk file inside the phone host's APK folder.",
        mutates: true,
        shape: Shape::Plain,
        schema: || object(json!({ "path": { "type": "string" } }), &["path"]),
    },
    Spec {
        name: "phone_list_packages",
        kind: BoxKind::Phone,
        action: "list_packages",
        description: "List the package names of the apps on the phone. Set third_party to list only installed (non-system) apps.",
        mutates: false,
        shape: Shape::Packages,
        schema: || object(json!({ "third_party": { "type": "boolean", "default": false } }), &[]),
    },
    Spec {
        name: "phone_ui_dump",
        kind: BoxKind::Phone,
        action: "ui_dump",
        description: "Read the phone's current screen as UI XML: every element with its text and bounds. Cheaper and more precise than a screenshot for finding where to tap.",
        mutates: false,
        shape: Shape::Plain,
        schema: no_parameters,
    },
];

struct Inner {
    browser: Arc<BrowserProvider>,
    remote: Arc<RemoteBrowserPool>,
    phones: bool,
    idle: Duration,
    after_turn: Duration,
    maintenance: std::sync::Once,
}

impl Inner {
    /// Start background upkeep on first use. It holds no strong reference,
    /// so it ends when the provider is dropped.
    fn start_maintenance(self: &Arc<Self>) {
        self.maintenance.call_once(|| {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(MAINTENANCE_TICK).await;
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    inner
                        .remote
                        .maintain_devices(inner.idle, inner.after_turn, |session_id| {
                            inner.browser.session_has_browser(session_id)
                        })
                        .await;
                }
            });
        });
    }
}

/// Offers the `desktop_*` tools, and the `phone_*` tools when phones are
/// switched on, to every turn that belongs to a session.
pub struct DeviceProvider {
    inner: Arc<Inner>,
}

impl DeviceProvider {
    /// `None` for the local browser backend: there is no box to control.
    /// `idle` is how long an unused device box is kept before it is given
    /// back; `after_turn` how long after its session's last turn ended.
    /// `phones` offers the `phone_*` tools.
    pub fn new(
        browser: Arc<BrowserProvider>,
        phones: bool,
        idle: Duration,
        after_turn: Duration,
    ) -> Option<Self> {
        let remote = browser.remote_pool()?;
        Some(Self {
            inner: Arc::new(Inner {
                browser,
                remote,
                phones,
                idle,
                after_turn,
                maintenance: std::sync::Once::new(),
            }),
        })
    }
}

#[async_trait]
impl CapabilityProvider for DeviceProvider {
    fn id(&self) -> &str {
        "device"
    }

    async fn tools(&self, ctx: &SessionContext) -> Vec<SharedTool> {
        // The box belongs to a session; a turn without one has no box.
        let Some(session_id) = ctx.session_id.as_deref() else {
            return Vec::new();
        };
        SPECS
            .iter()
            .filter(|spec| spec.kind == BoxKind::Desktop || self.inner.phones)
            .map(|spec| {
                Arc::new(DeviceTool {
                    spec,
                    inner: self.inner.clone(),
                    session_id: session_id.to_string(),
                }) as SharedTool
            })
            .collect()
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ready
    }
}

struct DeviceTool {
    spec: &'static Spec,
    inner: Arc<Inner>,
    session_id: String,
}

#[async_trait]
impl AgentTool for DeviceTool {
    fn name(&self) -> &str {
        self.spec.name
    }
    fn description(&self) -> &str {
        self.spec.description
    }
    fn parameters(&self) -> Value {
        (self.spec.schema)()
    }
    fn requires_permission(&self) -> bool {
        // Looking never changes the box; everything else does.
        self.spec.mutates
    }
    fn writes_files(&self) -> bool {
        false
    }
    fn concurrency(&self) -> Concurrency {
        if self.spec.mutates {
            Concurrency::Exclusive
        } else {
            Concurrency::Shared
        }
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.inner.start_maintenance();
        let reply = self
            .inner
            .remote
            .device_action(
                self.spec.kind,
                &self.session_id,
                self.spec.action,
                &args,
                self.spec.mutates,
            )
            .await?;
        // Converting a big picture is too slow for the async threads.
        let spec = self.spec;
        tokio::task::spawn_blocking(move || render(spec, reply))
            .await
            .map_err(|error| format!("{} failed: {error}", spec.name))?
    }
}

fn render(spec: &Spec, reply: DeviceReply) -> Result<AgentToolResult, String> {
    let kind = spec.kind.as_str();
    match (spec.shape, reply) {
        (Shape::Image, DeviceReply::Png(bytes)) => {
            let png = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let (data, mime_type) = if png.len() <= MAX_TOOL_RESULT_IMAGE_BYTES {
                (png, "image/png")
            } else {
                // Still too big or unreadable: the PNG goes on, and the agent
                // loop replaces it with a note that says so.
                smaller_picture(&bytes).map_or((png, "image/png"), |jpeg| (jpeg, "image/jpeg"))
            };
            Ok(AgentToolResult {
                content: vec![
                    Content::text("screenshot:"),
                    Content::Image {
                        data,
                        mime_type: mime_type.to_string(),
                    },
                ],
                ..Default::default()
            })
        }
        (Shape::Image, DeviceReply::Json(_)) | (_, DeviceReply::Png(_)) => Err(format!(
            "{kind}_action_failed: bad_output: the pool answered {} with the wrong kind of data",
            spec.name
        )),
        (Shape::Packages, DeviceReply::Json(list)) => Ok(AgentToolResult::text(
            json!({ "packages": list }).to_string(),
        )),
        (Shape::Plain, DeviceReply::Json(Value::Null)) => Ok(AgentToolResult::text("ok")),
        (Shape::Plain, DeviceReply::Json(Value::String(text))) => Ok(AgentToolResult::text(text)),
        (Shape::Plain, DeviceReply::Json(value)) => Ok(AgentToolResult::text(value.to_string())),
    }
}

/// The picture as a base64 JPEG that fits the model's image cap. It keeps its
/// width and height: click and tap positions are read off it.
fn smaller_picture(png: &[u8]) -> Option<String> {
    let mut decoder = png::Decoder::new(png);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    if reader.output_buffer_size() > MAX_PICTURE_BYTES {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let color = match frame.color_type {
        png::ColorType::Rgb => jpeg_encoder::ColorType::Rgb,
        png::ColorType::Rgba => jpeg_encoder::ColorType::Rgba,
        png::ColorType::Grayscale => jpeg_encoder::ColorType::Luma,
        _ => return None,
    };
    let (width, height) = (
        u16::try_from(frame.width).ok()?,
        u16::try_from(frame.height).ok()?,
    );
    [80, 60, 40, 20].into_iter().find_map(|quality| {
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, quality)
            .encode(&pixels[..frame.buffer_size()], width, height, color)
            .ok()?;
        let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
        (data.len() <= MAX_TOOL_RESULT_IMAGE_BYTES).then_some(data)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::browser::remote::mock::{error_json, lease_json, MockPool};
    use crate::tools::browser::BrowserProviderConfig;

    fn device_provider(pool: &MockPool, phones: bool) -> (DeviceProvider, Arc<BrowserProvider>) {
        let browser = Arc::new(BrowserProvider::with_config(BrowserProviderConfig {
            remote: Some(pool.config()),
            ..BrowserProviderConfig::default()
        }));
        let provider = DeviceProvider::new(
            browser.clone(),
            phones,
            Duration::from_secs(900),
            Duration::from_secs(300),
        )
        .expect("remote backend");
        (provider, browser)
    }

    fn session(id: &str) -> SessionContext {
        SessionContext {
            session_id: Some(id.to_string()),
            ..SessionContext::default()
        }
    }

    async fn tool(provider: &DeviceProvider, session_id: &str, name: &str) -> SharedTool {
        provider
            .tools(&session(session_id))
            .await
            .into_iter()
            .find(|tool| tool.name() == name)
            .unwrap_or_else(|| panic!("{name} is offered"))
    }

    fn text(result: &AgentToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(Content::as_text)
            .collect::<Vec<_>>()
            .join("")
    }

    /// Leases anything; answers each action from `result`.
    async fn pool_answering(result: Value) -> MockPool {
        MockPool::start(move |request| {
            if request.path == "/sessions" {
                let mut lease = lease_json(1);
                lease["kind"] = request.body["kind"].clone();
                (201, lease)
            } else {
                (200, json!({ "result": result }))
            }
        })
        .await
    }

    #[tokio::test]
    async fn local_backend_has_no_device_tools_and_a_turn_without_a_session_gets_none() {
        let local = Arc::new(BrowserProvider::with_config(
            BrowserProviderConfig::default(),
        ));
        assert!(DeviceProvider::new(
            local,
            true,
            Duration::from_secs(1),
            Duration::from_secs(300)
        )
        .is_none());

        let pool = pool_answering(Value::Null).await;
        let (provider, _) = device_provider(&pool, true);
        assert!(provider.tools(&SessionContext::default()).await.is_empty());
        assert!(
            pool.calls().is_empty(),
            "listing tools never calls the pool"
        );
    }

    #[tokio::test]
    async fn tool_names_schemas_and_permissions_follow_the_contract() {
        let pool = pool_answering(Value::Null).await;
        let (desktop_only, _) = device_provider(&pool, false);
        let names: Vec<String> = desktop_only
            .tools(&session("s1"))
            .await
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "desktop_screenshot",
                "desktop_click",
                "desktop_move",
                "desktop_drag",
                "desktop_type",
                "desktop_key",
                "desktop_scroll"
            ]
        );

        let (with_phones, _) = device_provider(&pool, true);
        let tools = with_phones.tools(&session("s1")).await;
        let phone: Vec<&str> = tools
            .iter()
            .map(|tool| tool.name())
            .filter(|name| name.starts_with("phone_"))
            .collect();
        assert_eq!(
            phone,
            [
                "phone_screenshot",
                "phone_screen_size",
                "phone_tap",
                "phone_swipe",
                "phone_type",
                "phone_key",
                "phone_open_url",
                "phone_launch",
                "phone_install_apk",
                "phone_list_packages",
                "phone_ui_dump"
            ]
        );
        assert_eq!(tools.len(), 18);
        let reads = [
            "desktop_screenshot",
            "phone_screenshot",
            "phone_screen_size",
            "phone_list_packages",
            "phone_ui_dump",
        ];
        for tool in &tools {
            let schema = tool.parameters();
            assert_eq!(schema["type"], "object", "{}", tool.name());
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name());
            for required in schema["required"].as_array().unwrap() {
                assert!(
                    schema["properties"]
                        .get(required.as_str().unwrap())
                        .is_some(),
                    "{} requires an undeclared parameter",
                    tool.name()
                );
            }
            let read_only = reads.contains(&tool.name());
            assert_eq!(tool.requires_permission(), !read_only, "{}", tool.name());
            assert_eq!(
                tool.concurrency() == Concurrency::Shared,
                read_only,
                "{}",
                tool.name()
            );
            assert!(!tool.writes_files(), "{} works on the box", tool.name());
        }
        assert!(
            pool.calls().is_empty(),
            "listing tools never calls the pool"
        );
    }

    #[tokio::test]
    async fn each_tool_sends_its_action_and_arguments_to_its_own_route() {
        let pool = pool_answering(Value::Null).await;
        let (provider, _) = device_provider(&pool, true);
        for (name, args, route, body) in [
            (
                "desktop_click",
                json!({"x": 5, "y": 6, "button": "right"}),
                "/sessions/s1/desktop",
                json!({"action": "click", "x": 5, "y": 6, "button": "right"}),
            ),
            (
                "desktop_type",
                json!({"text": "$(reboot); caf\u{e9}"}),
                "/sessions/s1/desktop",
                json!({"action": "type", "text": "$(reboot); caf\u{e9}"}),
            ),
            (
                "desktop_key",
                json!({"key": "ctrl+shift+t"}),
                "/sessions/s1/desktop",
                json!({"action": "key", "key": "ctrl+shift+t"}),
            ),
            (
                "phone_swipe",
                json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 500}),
                "/sessions/s1/phone",
                json!({"action": "swipe", "x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 500}),
            ),
            (
                "phone_open_url",
                json!({"url": "https://example.com/a?b=c"}),
                "/sessions/s1/phone",
                json!({"action": "open_url", "url": "https://example.com/a?b=c"}),
            ),
            (
                "phone_install_apk",
                json!({"path": "/apks/app.apk"}),
                "/sessions/s1/phone",
                json!({"action": "install_apk", "path": "/apks/app.apk"}),
            ),
        ] {
            let result = tool(&provider, "s1", name)
                .await
                .execute("call", args)
                .await
                .unwrap();
            assert_eq!(text(&result), "ok", "{name}");
            let sent = pool.seen().pop().unwrap();
            assert_eq!((sent.path.as_str(), &sent.body), (route, &body), "{name}");
        }
        // One desktop lease and one phone lease for the whole session.
        let leases: Vec<Value> = pool
            .seen()
            .into_iter()
            .filter(|request| request.path == "/sessions")
            .map(|request| request.body)
            .collect();
        assert_eq!(
            leases,
            [
                json!({"session_id": "s1", "headful": true}),
                json!({"session_id": "s1", "kind": "phone"})
            ]
        );
    }

    #[tokio::test]
    async fn results_are_shaped_for_the_model() {
        let pool = pool_answering(json!(["com.a.b", "com.c.d"])).await;
        let (provider, _) = device_provider(&pool, true);
        let listed = tool(&provider, "s1", "phone_list_packages")
            .await
            .execute("call", json!({}))
            .await
            .unwrap();
        assert_eq!(text(&listed), r#"{"packages":["com.a.b","com.c.d"]}"#);

        let pool = pool_answering(json!("<?xml version='1.0'?><hierarchy/>")).await;
        let (provider, _) = device_provider(&pool, true);
        let dump = tool(&provider, "s1", "phone_ui_dump")
            .await
            .execute("call", json!({}))
            .await
            .unwrap();
        assert_eq!(text(&dump), "<?xml version='1.0'?><hierarchy/>");

        let pool = pool_answering(json!({"width": 720, "height": 1280})).await;
        let (provider, _) = device_provider(&pool, true);
        let size = tool(&provider, "s1", "phone_screen_size")
            .await
            .execute("call", json!({}))
            .await
            .unwrap();
        assert_eq!(text(&size), r#"{"height":1280,"width":720}"#);

        // A screenshot tool never passes JSON off as an image.
        let error = tool(&provider, "s1", "desktop_screenshot")
            .await
            .execute("call", json!({}))
            .await
            .unwrap_err();
        assert!(error.starts_with("desktop_action_failed:"), "{error}");
    }

    #[test]
    fn a_png_answer_becomes_an_image_the_model_can_see() {
        let spec = SPECS
            .iter()
            .find(|spec| spec.name == "phone_screenshot")
            .unwrap();
        let result = render(spec, DeviceReply::Png(b"\x89PNG".to_vec())).unwrap();
        assert_eq!(result.content.len(), 2);
        match &result.content[1] {
            Content::Image { data, mime_type } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(data, "iVBORw==");
            }
            other => panic!("not an image: {other:?}"),
        }
        let tap = SPECS.iter().find(|spec| spec.name == "phone_tap").unwrap();
        assert!(render(tap, DeviceReply::Png(Vec::new()))
            .unwrap_err()
            .starts_with("phone_action_failed:"));
    }

    #[test]
    fn a_png_too_big_for_the_model_becomes_a_full_size_jpeg() {
        // Noise barely compresses as PNG, like a photo on the screen.
        fn noisy_png(width: u32, height: u32, color: png::ColorType) -> Vec<u8> {
            let mut seed = 7u32;
            let pixels: Vec<u8> = (0..width as usize * height as usize * color.samples())
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (i / 9_000) as u8 / 2 + (seed >> 27) as u8
                })
                .collect();
            let mut out = Vec::new();
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&pixels).unwrap();
            drop(writer);
            out
        }
        let picture = |bytes: Vec<u8>| {
            let result = render(&SPECS[0], DeviceReply::Png(bytes)).unwrap();
            let Content::Image { data, mime_type } = &result.content[1] else {
                panic!("not an image");
            };
            (data.clone(), mime_type.clone())
        };
        for color in [
            png::ColorType::Rgb,
            png::ColorType::Rgba,
            png::ColorType::Grayscale,
        ] {
            let bytes = noisy_png(1280, 800, color);
            assert!(bytes.len() > MAX_TOOL_RESULT_IMAGE_BYTES, "{color:?}");
            let (data, mime_type) = picture(bytes);
            assert_eq!(mime_type, "image/jpeg", "{color:?}");
            assert!(data.len() <= MAX_TOOL_RESULT_IMAGE_BYTES, "{color:?}");
            let jpeg = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            // The frame header: marker, length, precision, height, width.
            let frame = jpeg
                .windows(9)
                .find(|w| w[..2] == [0xff, 0xc0] && w[4] == 8)
                .expect("baseline JPEG");
            let size = |at: usize| u16::from_be_bytes([frame[at], frame[at + 1]]);
            assert_eq!((size(7), size(5)), (1280, 800), "{color:?}");
        }
        // A small PNG stays exact, and a broken big one is passed on for the
        // agent loop to report.
        assert_eq!(
            picture(noisy_png(64, 64, png::ColorType::Rgb)).1,
            "image/png"
        );
        assert_eq!(picture(vec![0; 300_000]).1, "image/png");
    }

    #[tokio::test]
    async fn operator_takeover_refuses_changes_and_still_lets_the_agent_look() {
        let pool = pool_answering(Value::Null).await;
        let (provider, browser) = device_provider(&pool, true);
        let tap = tool(&provider, "s1", "phone_tap").await;
        let click = tool(&provider, "s1", "desktop_click").await;
        let point = json!({"x": 1, "y": 1});
        tap.execute("call", point.clone()).await.unwrap();
        click.execute("call", point.clone()).await.unwrap();

        let remote = browser.remote_pool().unwrap();
        // The browser's own takeover is the desktop box's lock.
        browser
            .take_over("s1", false)
            .expect("desktop box is leased");
        let blocked = click.execute("call", point.clone()).await.unwrap_err();
        assert!(
            blocked.starts_with("desktop_operator_control:"),
            "{blocked}"
        );
        tap.execute("call", point.clone())
            .await
            .expect("the phone is not taken over");

        remote.take_over_box(BoxKind::Phone, "s1", false).unwrap();
        let blocked = tap.execute("call", point.clone()).await.unwrap_err();
        assert!(blocked.starts_with("phone_operator_control:"), "{blocked}");
        tool(&provider, "s1", "phone_ui_dump")
            .await
            .execute("call", json!({}))
            .await
            .expect("looking is allowed");

        assert!(browser.release_takeover("s1"));
        assert!(remote.release_takeover_box(BoxKind::Phone, "s1"));
        click.execute("call", point.clone()).await.unwrap();
        tap.execute("call", point).await.unwrap();
    }

    #[tokio::test]
    async fn pool_failures_reach_the_tool_with_their_stable_first_word() {
        let pool = MockPool::start(|request| {
            if request.path == "/sessions" {
                (201, lease_json(1))
            } else {
                (
                    400,
                    error_json("invalid_action", "x must be an integer from 0 to 1279"),
                )
            }
        })
        .await;
        let (provider, _) = device_provider(&pool, true);
        let error = tool(&provider, "s1", "desktop_move")
            .await
            .execute("call", json!({"x": 99999, "y": 1}))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "desktop_invalid_request: invalid_action: x must be an integer from 0 to 1279"
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let browser = Arc::new(BrowserProvider::with_config(BrowserProviderConfig {
            remote: Some(crate::tools::browser::remote::mock::config(&url)),
            ..BrowserProviderConfig::default()
        }));
        let down = DeviceProvider::new(
            browser,
            true,
            Duration::from_secs(900),
            Duration::from_secs(300),
        )
        .unwrap();
        for (name, word) in [
            ("desktop_screenshot", "desktop_host_unavailable:"),
            ("phone_screenshot", "phone_host_unavailable:"),
        ] {
            let error = tool(&down, "s1", name)
                .await
                .execute("call", json!({}))
                .await
                .unwrap_err();
            assert!(error.starts_with(word), "{error}");
            assert!(!error.contains("127.0.0.1"), "{error}");
        }
    }

    #[tokio::test]
    async fn sessions_never_share_a_box() {
        let pool = pool_answering(Value::Null).await;
        let (provider, _) = device_provider(&pool, false);
        for session_id in ["a", "b"] {
            tool(&provider, session_id, "desktop_key")
                .await
                .execute("call", json!({"key": "enter"}))
                .await
                .unwrap();
        }
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions/a/desktop",
                "POST /sessions",
                "POST /sessions/b/desktop"
            ]
        );
    }
}
