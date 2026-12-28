use super::WebPlayerEvent;
use anyhow::{Context as _, Result};
use block2::DynBlock;
use futures::channel::mpsc::UnboundedSender;
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::ProtocolObject, sel,
};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKInactiveSchedulingPolicy, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKScriptMessage, WKScriptMessageHandler,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};

const PAGE: &str = include_str!("web_player.html");
const MEDIA_KEYS: &str = include_str!("media_keys.js");
/// Spotify only plays in a page with an encrypted address. Nothing is loaded from this one.
const PAGE_ORIGIN: &str = "https://kaido-spotify.localhost/";
const MESSAGE_HANDLER: &str = "kaido";
/// Gives the page the same way to send messages as on Windows.
const MESSAGE_SCRIPT: &str = "window.ipc = { postMessage: (message) => \
     window.webkit.messageHandlers.kaido.postMessage(message) };";

struct ListenerState {
    events: UnboundedSender<WebPlayerEvent>,
}

define_class!(
    // SAFETY: NSObject has no requirements for its subclasses, and this has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ListenerState]
    struct Listener;

    unsafe impl NSObjectProtocol for Listener {}

    unsafe impl WKScriptMessageHandler for Listener {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_message(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            // SAFETY: WebKit calls this on the main thread with a valid message.
            let body = unsafe { message.body() };
            let Some(body) = body.downcast_ref::<NSString>() else {
                log::warn!("A message of the Spotify player is not text");
                return;
            };
            match serde_json::from_str::<WebPlayerEvent>(&body.to_string()) {
                Ok(event) => {
                    if self.ivars().events.unbounded_send(event).is_err() {
                        log::debug!("nothing listens to the Spotify player anymore");
                    }
                }
                Err(error) => log::warn!("Unknown message of the Spotify player: {error}"),
            }
        }
    }

    unsafe impl WKNavigationDelegate for Listener {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _: &WKWebView,
            action: &WKNavigationAction,
            decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: WebKit calls this on the main thread with a valid action.
            let is_allowed = unsafe {
                // Spotify's player works in a frame of its own. Without a frame, it's a new window.
                action.targetFrame().is_some_and(|frame| {
                    !frame.isMainFrame()
                        || action
                            .request()
                            .URL()
                            .and_then(|url| url.absoluteString())
                            .is_some_and(|url| url.to_string().starts_with(PAGE_ORIGIN))
                })
            };
            decide.call((if is_allowed {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }
    }
);

pub(super) struct Page {
    view: Retained<WKWebView>,
    /// Never shown, but macOS plays no sound for a page without a window.
    window: Retained<NSWindow>,
    /// The page only has a weak reference to it.
    _listener: Retained<Listener>,
}

impl Page {
    pub(super) fn open(events: UnboundedSender<WebPlayerEvent>) -> Result<Self> {
        let main_thread = MainThreadMarker::new().context("not on the main thread")?;
        let listener = Listener::alloc(main_thread).set_ivars(ListenerState { events });
        // SAFETY: `init` of NSObject has this signature.
        let listener: Retained<Listener> = unsafe { msg_send![super(listener), init] };
        let frame = CGRect::new(CGPoint::new(0., 0.), CGSize::new(300., 200.));

        // SAFETY: All of this is on the main thread, and the handler is an object of the class that
        // is expected.
        unsafe {
            let configuration = WKWebViewConfiguration::new(main_thread);
            configuration
                .setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(main_thread));
            configuration
                .setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
            let preferences = configuration.preferences();
            // Otherwise macOS puts the page to sleep after some seconds, because nobody sees it.
            // Then it misses it when Spotify tells it to play. macOS 14 is the first to have this.
            if preferences.respondsToSelector(sel!(setInactiveSchedulingPolicy:)) {
                preferences.setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
            } else {
                log::warn!("macOS can pause the Spotify player while it is idle");
            }
            let controller = configuration.userContentController();
            controller.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*listener),
                &NSString::from_str(MESSAGE_HANDLER),
            );
            controller.addUserScript(
                &WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                    WKUserScript::alloc(main_thread),
                    &NSString::from_str(MESSAGE_SCRIPT),
                    WKUserScriptInjectionTime::AtDocumentStart,
                    true,
                ),
            );
            controller.addUserScript(
                &WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                    WKUserScript::alloc(main_thread),
                    &NSString::from_str(MEDIA_KEYS),
                    WKUserScriptInjectionTime::AtDocumentStart,
                    false,
                ),
            );

            let view = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(main_thread),
                frame,
                &configuration,
            );
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*listener)));
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main_thread),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                // A window that is never shown would never be created, and the page would stall.
                false,
            );
            // Rust releases it.
            window.setReleasedWhenClosed(false);
            window.setExcludedFromWindowsMenu(true);
            window.setContentView(Some(&view));

            let address = NSURL::URLWithString(&NSString::from_str(PAGE_ORIGIN))
                .context("the address of the player is not valid")?;
            view.loadHTMLString_baseURL(&NSString::from_str(PAGE), Some(&address));
            Ok(Self {
                view,
                window,
                _listener: listener,
            })
        }
    }

    pub(super) fn run_script(&self, script: String) {
        // SAFETY: The view only exists on the main thread.
        unsafe {
            self.view
                .evaluateJavaScript_completionHandler(&NSString::from_str(&script), None);
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: The view and the window only exist on the main thread.
        unsafe {
            // The controller holds on to the listener until then.
            self.view
                .configuration()
                .userContentController()
                .removeScriptMessageHandlerForName(&NSString::from_str(MESSAGE_HANDLER));
            self.view.stopLoading();
        }
        self.window.setContentView(None);
        self.window.close();
    }
}
