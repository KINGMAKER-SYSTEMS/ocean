//! Alerts when Ocean needs an answer, on a connected device.
//!
//! This turns them on and off. Ocean sends them (`devices/alerts.rs` in the daemon)
//! and the service worker shows them (`public/sw.js`). An alert says nothing by
//! itself, so nobody but this device and Ocean learns what waits.

use gloo_net::http::{Request, RequestBuilder};
use js_sys::Reflect;
use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen::{closure::Closure, JsCast as _, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{
    MessageEvent, Notification, NotificationPermission, PushManager, PushSubscription,
    PushSubscriptionOptionsInit, ServiceWorkerRegistration,
};

use crate::{
    daemon::{local_storage, Daemon},
    device::within,
    waiting::AskedIn,
};

const ROUTE: &str = "/v1/devices/self/alerts";
/// Ocean itself may wait ten seconds for the push service.
const LIMIT_MS: u32 = 15_000;
/// As in `public/sw.js`.
const TAG: &str = "ocean-waiting";
const LIST_LINK: &str = "?waiting=1";
/// The person does not want to be asked again.
const DISMISSED_KEY: &str = "ocean.alerts.dismissed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stand {
    /// Ocean or the browser did not say yet.
    Unknown,
    /// This browser has no alerts.
    Missing,
    /// On an iPhone only an app on the Home Screen has them.
    HomeScreen,
    Blocked,
    Off,
    On,
}

impl Stand {
    fn text(self) -> &'static str {
        match self {
            Self::Unknown | Self::Missing => "",
            Self::HomeScreen => "Add Ocean to your Home Screen to get alerts.",
            Self::Blocked => {
                "Alerts are blocked. Allow them for Ocean in the settings of this device."
            }
            Self::Off => "Get an alert when Ocean needs you.",
            Self::On => "This device gets an alert when Ocean needs you.",
        }
    }
}

/// What a start of the app does about the alerts.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// The browser has a subscription. Ocean may have lost it, or have an older one.
    Send,
    /// They were on, and the browser has dropped its subscription or Ocean has
    /// another key now.
    Renew,
    Nothing(Stand),
}

/// `subscribed` is whether the browser's subscription is for Ocean's key, if it has
/// one, and `on` whether Ocean has one.
fn next(permission: NotificationPermission, subscribed: Option<bool>, on: bool) -> Next {
    match (permission, subscribed) {
        (NotificationPermission::Denied, _) => Next::Nothing(Stand::Blocked),
        (NotificationPermission::Granted, Some(true)) => Next::Send,
        (NotificationPermission::Granted, Some(false)) => Next::Renew,
        (NotificationPermission::Granted, None) if on => Next::Renew,
        _ => Next::Nothing(Stand::Off),
    }
}

#[derive(Clone, Copy)]
pub struct Alerts {
    stand: RwSignal<Stand>,
    /// Ocean's public key.
    key: RwSignal<Option<String>>,
    /// What came of the last thing the person did.
    news: RwSignal<Option<Result<&'static str, String>>>,
    busy: RwSignal<bool>,
    dismissed: RwSignal<bool>,
}

impl Alerts {
    pub fn new() -> Self {
        let dismissed = local_storage().and_then(|storage| storage.get_item(DISMISSED_KEY).ok()?);
        Self {
            stand: RwSignal::new(Stand::Unknown),
            key: RwSignal::new(None),
            news: RwSignal::new(None),
            busy: RwSignal::new(false),
            dismissed: RwSignal::new(dismissed.is_some()),
        }
    }

    /// Whether this browser can have alerts, as far as it is known.
    pub fn exist(self) -> bool {
        self.stand.get() != Stand::Missing
    }

    /// Compare the browser with Ocean.
    pub fn check(self) {
        self.work(async move { self.look().await.map(|stand| (stand, None)) });
    }

    async fn look(self) -> Result<Stand, String> {
        if let Some(stand) = without_push() {
            return Ok(stand);
        }
        let answer = ask(Request::get(ROUTE), None).await?;
        let key = answer["key"].as_str().ok_or("Ocean has no alerts.")?;
        self.key.set(Some(key.into()));
        let subscription = subscription().await;
        let same = subscription.as_ref().map(|one| key_of(one) == key);
        match next(Notification::permission(), same, answer["on"] == true) {
            Next::Nothing(stand) => return Ok(stand),
            Next::Send => send(&subscription.expect("it has this key")).await?,
            Next::Renew => {
                // Some browsers give a new one only after a tap.
                let Ok(subscription) = subscribe(key).await else {
                    return Ok(Stand::Off);
                };
                send(&subscription).await?;
            }
        }
        Ok(Stand::On)
    }

    /// Only for a tap: a browser asks the person at no other time.
    fn turn_on(self) {
        let Some(key) = self.key.get_untracked() else {
            return;
        };
        let asked = Notification::request_permission();
        self.work(async move {
            let asked = JsFuture::from(asked.map_err(|_| NOT_NOW)?);
            asked.await.map_err(|_| NOT_NOW)?;
            match Notification::permission() {
                NotificationPermission::Granted => {}
                NotificationPermission::Denied => return Ok((Stand::Blocked, None)),
                _ => return Ok((Stand::Off, None)),
            }
            let subscription = subscribe(&key).await.map_err(|_| NOT_NOW)?;
            if let Err(why) = send(&subscription).await {
                unsubscribe().await;
                return Err(why);
            }
            Ok((Stand::On, None))
        });
    }

    fn turn_off(self) {
        self.dismiss();
        self.work(async move {
            // Ocean first: a browser that has none while Ocean still does gets one again.
            ask(Request::delete(ROUTE), None).await?;
            unsubscribe().await;
            Ok((Stand::Off, None))
        });
    }

    fn test(self) {
        self.work(async move {
            ask(Request::post(&format!("{ROUTE}/test")), None).await?;
            Ok((Stand::On, Some("The alert is on its way.")))
        });
    }

    fn dismiss(self) {
        if let Some(storage) = local_storage() {
            let _ = storage.set_item(DISMISSED_KEY, "1");
        }
        self.dismissed.set(true);
    }

    /// One thing at a time.
    fn work(
        self,
        work: impl std::future::Future<Output = Result<(Stand, Option<&'static str>), String>> + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.news.set(None);
        spawn_local(async move {
            match work.await {
                Ok((stand, news)) => {
                    self.stand.set(stand);
                    self.news.set(news.map(Ok));
                }
                Err(why) => self.news.set(Some(Err(why))),
            }
            self.busy.set(false);
        });
    }
}

const NOT_NOW: &str = "This browser did not turn alerts on. Try again.";

/// Why this browser has no alerts here, if it has none.
fn without_push() -> Option<Stand> {
    let (window, navigator) = (window(), window().navigator());
    let has = |object: &JsValue, name: &str| Reflect::has(object, &name.into()) == Ok(true);
    if has(&window, "PushManager")
        && has(&window, "Notification")
        && has(&navigator, "serviceWorker")
    {
        return None;
    }
    // Only Apple's browsers have it, and it is false outside the Home Screen app.
    let standalone = Reflect::get(&navigator, &"standalone".into());
    Some(if standalone == Ok(JsValue::FALSE) {
        Stand::HomeScreen
    } else {
        Stand::Missing
    })
}

/// Ocean's answer, or what to tell the person.
async fn ask(request: RequestBuilder, body: Option<Value>) -> Result<Value, String> {
    let answer = within(LIMIT_MS, request, |request| match body {
        Some(body) => request.json(&body),
        None => request.build(),
    });
    let silent = || "Ocean did not answer. Try again.".to_string();
    let answer = answer.await.map_err(|_| silent())?;
    let (ok, answer) = (answer.ok(), answer.json::<Value>().await);
    let answer = answer.map_err(|_| silent())?;
    if ok {
        Ok(answer)
    } else {
        Err(answer["message"].as_str().map_or_else(silent, Into::into))
    }
}

async fn send(subscription: &PushSubscription) -> Result<(), String> {
    let body = json!({ "endpoint": subscription.endpoint() });
    ask(Request::put(ROUTE), Some(body)).await.map(|_| ())
}

async fn registration() -> Option<ServiceWorkerRegistration> {
    let workers = window().navigator().service_worker();
    let registration = JsFuture::from(workers.get_registration()).await.ok()?;
    registration.dyn_into().ok()
}

async fn subscription() -> Option<PushSubscription> {
    let manager = registration().await?.push_manager().ok()?;
    let subscription = JsFuture::from(manager.get_subscription().ok()?).await;
    subscription.ok()?.dyn_into().ok()
}

fn key_of(subscription: &PushSubscription) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let key = subscription.options().application_server_key();
    let key = key.ok().flatten().map(|key| js_sys::Uint8Array::new(&key));
    URL_SAFE_NO_PAD.encode(key.map(|key| key.to_vec()).unwrap_or_default())
}

/// A new subscription for this key, in place of any other.
async fn subscribe(key: &str) -> Result<PushSubscription, JsValue> {
    unsubscribe().await;
    let registration = registration().await.ok_or(JsValue::NULL)?;
    let manager: PushManager = registration.push_manager()?;
    let options = PushSubscriptionOptionsInit::new();
    options.set_user_visible_only(true);
    options.set_application_server_key(&key.into());
    let subscription = manager.subscribe_with_options(&options)?;
    JsFuture::from(subscription).await?.dyn_into()
}

/// This browser takes no more alerts, also if Ocean still sends some.
pub(crate) async fn unsubscribe() {
    if without_push().is_some() {
        return;
    }
    if let Some(subscription) = subscription().await {
        if let Ok(gone) = subscription.unsubscribe() {
            let _ = JsFuture::from(gone).await;
        }
    }
}

/// Take the alert off the screen.
async fn clear_shown() {
    if without_push().is_some() {
        return;
    }
    let Some(registration) = registration().await else {
        return;
    };
    let Ok(shown) = registration.get_notifications() else {
        return;
    };
    let Ok(shown) = JsFuture::from(shown).await else {
        return;
    };
    for alert in js_sys::Array::from(&shown) {
        let alert: Notification = alert.unchecked_into();
        if alert.tag().as_deref() == Some(TAG) {
            alert.close();
        }
    }
}

/// What the alerts of a connected device need from the app as long as it runs.
/// `on_question` goes to one chat and `on_list` to all that waits.
pub fn follow(
    alerts: Alerts,
    daemon: &Daemon,
    on_question: Callback<AskedIn>,
    on_list: impl Fn() + Copy + 'static,
) {
    let (device, ready) = (daemon.device, daemon.endpoint_ready);
    let is_on = Memo::new(move |_| device.is_on() && ready.get());
    Effect::new(move |_| {
        if !is_on.get() {
            return;
        }
        alerts.check();
        // A tapped alert opened the app.
        if window().location().search().as_deref() == Ok(LIST_LINK) {
            if let Ok(history) = window().history() {
                let _ = history.replace_state_with_url(&JsValue::NULL, "", Some("/"));
            }
            on_list();
        }
    });

    // An alert is of no more use once the person is here or nothing waits.
    let (permissions, forms) = (daemon.permission_list, daemon.open_forms);
    let seen_or_over = Memo::new(move |_| {
        let over = permissions.with(Vec::is_empty) && forms.with(Vec::is_empty);
        (!device.is_hidden(), over)
    });
    Effect::new(move |_| {
        let (seen, over) = seen_or_over.get();
        if is_on.get() && (seen || over) {
            spawn_local(clear_shown());
        }
    });

    // An app that was open already is told of the tap.
    Effect::new(move |_| {
        if without_push().is_some() {
            return;
        }
        let tapped = Closure::<dyn Fn(MessageEvent)>::new(move |event: MessageEvent| {
            let data = js_sys::JSON::stringify(&event.data()).ok();
            let data = data.and_then(|data| data.as_string()).unwrap_or_default();
            match tapped_question(&data) {
                Some(Some(chat)) => on_question.run(chat),
                Some(None) => on_list(),
                None => {}
            }
        });
        let workers = window().navigator().service_worker();
        let tapped = tapped.into_js_value();
        let _ = workers.add_event_listener_with_callback("message", tapped.unchecked_ref());
    });
}

/// The chat that a tapped alert is about, or None for the list. The worker also
/// sends other messages.
fn tapped_question(message: &str) -> Option<Option<AskedIn>> {
    let message: Value = serde_json::from_str(message).ok()?;
    let text = |name: &str| message[name].as_str().map(String::from);
    (text("type")? == "OPEN_QUESTION").then(|| {
        let title = text("title").unwrap_or_default();
        text("chat").map(|id| AskedIn::Chat { id, title })
    })
}

/// One line that offers alerts on a device that has none, until it is dismissed.
#[component]
pub fn AlertsOffer(alerts: Alerts) -> impl IntoView {
    let shows = move || {
        let wanted = matches!(
            alerts.stand.get(),
            Stand::Off | Stand::HomeScreen | Stand::Blocked
        );
        wanted && !alerts.dismissed.get()
    };
    view! {
        <Show when=shows>
            <div class="ocean-device-notice" role="status">
                <span>
                    {move || match alerts.news.get() {
                        Some(Err(why)) => why,
                        _ => alerts.stand.get().text().to_string(),
                    }}
                </span>
                <Show when=move || alerts.stand.get() == Stand::Off>
                    <button
                        type="button"
                        class="ocean-device-notice__do"
                        disabled=move || alerts.busy.get()
                        on:click=move |_| alerts.turn_on()
                    >
                        "Turn on"
                    </button>
                </Show>
                <button
                    type="button"
                    class="ocean-device-notice__close"
                    aria-label="Dismiss"
                    on:click=move |_| alerts.dismiss()
                >
                    <crate::icons::Close />
                </button>
            </div>
        </Show>
    }
}

/// The setting: alerts on, off or blocked, and a test.
#[component]
pub fn AlertsDialog(alerts: Alerts, on_close: Callback<()>) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    Effect::new(move |_| {
        if let Some(dialog) = dialog.get() {
            let _ = dialog.show_modal();
            // The person may have changed the settings of the device meanwhile.
            alerts.check();
        }
    });
    let busy = move || alerts.busy.get();
    view! {
        <dialog
            node_ref=dialog
            class="ocean-accounts"
            aria-labelledby="ocean-alerts-title"
            on:keydown=move |event| if event.key() == "Escape" { event.stop_propagation() }
            on:cancel=move |event: web_sys::Event| {
                event.prevent_default();
                on_close.run(());
            }
        >
            <h2 id="ocean-alerts-title">"Alerts"</h2>
            <p>{move || alerts.stand.get().text()}</p>
            {move || alerts.news.get().map(|news| match news {
                Ok(done) => view! { <p role="status">{done}</p> }.into_any(),
                Err(why) => view! {
                    <p class="ocean-accounts__error" role="alert">{why}</p>
                }.into_any(),
            })}
            <div class="ocean-disconnect__actions">
                <button type="button" on:click=move |_| on_close.run(())>"Close"</button>
                <Show when=move || alerts.stand.get() == Stand::Off>
                    <button type="button" disabled=busy on:click=move |_| alerts.turn_on()>
                        "Turn on"
                    </button>
                </Show>
                <Show when=move || alerts.stand.get() == Stand::On>
                    <button type="button" disabled=busy on:click=move |_| alerts.turn_off()>
                        "Turn off"
                    </button>
                    <button type="button" disabled=busy on:click=move |_| alerts.test()>
                        "Send a test alert"
                    </button>
                </Show>
            </div>
        </dialog>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_sends_a_live_subscription_and_never_asks_the_person() {
        use NotificationPermission::{Default, Denied, Granted};
        for (permission, subscribed, on, expected) in [
            (Granted, Some(true), true, Next::Send),
            // Ocean forgot it, or the browser changed it.
            (Granted, Some(true), false, Next::Send),
            (Granted, Some(false), true, Next::Renew),
            (Granted, None, true, Next::Renew),
            (Granted, None, false, Next::Nothing(Stand::Off)),
            (Default, None, true, Next::Nothing(Stand::Off)),
            (Default, None, false, Next::Nothing(Stand::Off)),
            (Denied, None, true, Next::Nothing(Stand::Blocked)),
        ] {
            assert_eq!(next(permission, subscribed, on), expected, "{permission:?}");
        }
    }

    #[test]
    fn a_tapped_alert_leads_to_its_chat_or_to_the_list() {
        let chat = AskedIn::Chat {
            id: "a1".into(),
            title: "Fix the build".into(),
        };
        for (message, leads_to) in [
            (
                r#"{"type":"OPEN_QUESTION","chat":"a1","title":"Fix the build"}"#,
                Some(Some(chat)),
            ),
            (
                r#"{"type":"OPEN_QUESTION","chat":null,"title":""}"#,
                Some(None),
            ),
            (r#"{"type":"SW_INTEGRITY_FAILURE","url":"x"}"#, None),
            ("", None),
        ] {
            assert_eq!(tapped_question(message), leads_to, "{message}");
        }
    }

    #[test]
    fn the_service_worker_and_the_app_mean_the_same_alert_and_link() {
        let worker = include_str!("../../../public/sw.js");
        assert!(worker.contains(&format!("const ALERT_TAG = '{TAG}';")));
        assert!(worker.contains(&format!("'/{LIST_LINK}'")));
    }
}
