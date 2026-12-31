//! `PinshuoInputController`: the `IMKInputController` subclass IMK creates for each client, holding that client's [`Engine`].
//!
//! Keys arrive through `handleEvent:client:`: key-downs for pinyin, and `flagsChanged` for the voice key, a modifier that is held to talk (decision 0085), and for the Shift tap that switches Chinese / English mode.
//! Every entry point runs inside [`guard`], so a panic in Pinshuo hands the key back instead of aborting the server.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, ClassType, DefinedClass, MainThreadMarker};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType, NSMenu, NSMenuItem};
use objc2_foundation::{ns_string, NSArray, NSAttributedString, NSObject, NSUInteger};
use objc2_input_method_kit::{IMKInputController, IMKServer};
use pinshuo_macos_logic::engine::{Engine, LogLevel};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice_key::read_voice_key_name;
use pinshuo_macos_logic::keys::{voice_modifier, MacKey};

use super::microphone::CoreAudio;
use super::surface::ClientSurface;
use super::{app, guard, log};

#[derive(Default)]
pub struct Ivars {
    surface: RefCell<Option<Rc<ClientSurface>>>,
    engine: RefCell<Option<Engine>>,
}

define_class!(
    // SAFETY: IMKInputController can be subclassed; nothing here needs Drop handling beyond the ivars, and IMK calls every method on the main thread.
    #[unsafe(super(IMKInputController, NSObject))]
    #[name = "PinshuoInputController"]
    #[ivars = Ivars]
    pub struct Controller;

    impl Controller {
        #[unsafe(method_id(initWithServer:delegate:client:))]
        fn init_with_server(
            this: Allocated<Self>,
            server: Option<&IMKServer>,
            delegate: Option<&AnyObject>,
            client: Option<&AnyObject>,
        ) -> Option<Retained<Self>> {
            let this = this.set_ivars(Ivars::default());
            let this: Option<Retained<Self>> = unsafe { msg_send![super(this), initWithServer: server, delegate: delegate, client: client] };
            if let (Some(this), Some(client)) = (&this, client) {
                guard("initWithServer", (), || this.attach(client));
            }
            this
        }

        #[unsafe(method_id(menu))]
        fn menu(&self) -> Option<Retained<NSMenu>> {
            guard("menu", None, || MainThreadMarker::new().map(input_menu))
        }

        /// The input menu item; IMK sends its action to the controller.
        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            guard("openSettings", (), || {
                if let Some(ui) = UiClient::shared(super::FRONTEND_ID) {
                    ui.open_settings("");
                }
            })
        }

        #[unsafe(method(recognizedEvents:))]
        fn recognized_events(&self, _sender: Option<&AnyObject>) -> NSUInteger {
            (NSEventMask::KeyDown | NSEventMask::FlagsChanged).0 as NSUInteger
        }

        #[unsafe(method(handleEvent:client:))]
        fn handle_event(&self, event: Option<&NSEvent>, _sender: Option<&AnyObject>) -> bool {
            guard("handleEvent", false, || {
                let Some(event) = event else { return false };
                let engine = self.ivars().engine.borrow();
                let Some(engine) = engine.as_ref() else { return false };
                let (key_code, flags) = (event.keyCode(), event.modifierFlags().0 as u64);
                if event.r#type() == NSEventType::FlagsChanged {
                    let (voice_key, down_flag) = voice_modifier(&read_voice_key_name().0);
                    if key_code == voice_key {
                        engine.voice_key(flags & down_flag != 0);
                    }
                    engine.modifiers_changed(key_code, flags);
                    return false;
                }
                if event.r#type() != NSEventType::KeyDown {
                    return false;
                }
                let characters = event.characters().map(|s| s.to_string()).unwrap_or_default();
                engine.key_down(&MacKey::new(key_code, &characters, flags))
            })
        }

        #[unsafe(method(commitComposition:))]
        fn commit_composition(&self, _sender: Option<&AnyObject>) {
            guard("commitComposition", (), || {
                if let Some(engine) = self.ivars().engine.borrow().as_ref() {
                    engine.commit_composition();
                }
            })
        }

        #[unsafe(method_id(candidates:))]
        fn candidates(&self, _sender: Option<&AnyObject>) -> Option<Retained<NSArray>> {
            guard("candidates", None, || self.ivars().surface.borrow().as_ref().map(|surface| surface.candidate_array()))
        }

        #[unsafe(method(candidateSelected:))]
        fn candidate_selected(&self, candidate: Option<&NSAttributedString>) {
            guard("candidateSelected", (), || {
                let Some(candidate) = candidate else { return };
                let text = candidate.string().to_string();
                if let Some(engine) = self.ivars().engine.borrow().as_ref() {
                    if !engine.pick_text(&text) {
                        log(LogLevel::Warn, "candidateSelected: not on the current page");
                    }
                }
            })
        }

        #[unsafe(method(candidateSelectionChanged:))]
        fn candidate_selection_changed(&self, _candidate: Option<&NSAttributedString>) {
            // The highlight follows the Gateway's page, not the panel; moving it in the panel changes nothing.
        }

        #[unsafe(method(activateServer:))]
        fn activate_server(&self, sender: Option<&AnyObject>) {
            unsafe {
                let _: () = msg_send![super(self), activateServer: sender];
            }
            guard("activateServer", (), || {
                if let Some(engine) = self.ivars().engine.borrow().as_ref() {
                    engine.activate();
                }
            });
        }

        #[unsafe(method(deactivateServer:))]
        fn deactivate_server(&self, sender: Option<&AnyObject>) {
            guard("deactivateServer", (), || {
                if let Some(engine) = self.ivars().engine.borrow().as_ref() {
                    engine.deactivate();
                }
            });
            unsafe {
                let _: () = msg_send![super(self), deactivateServer: sender];
            }
        }

        #[unsafe(method(inputControllerWillClose))]
        fn will_close(&self) {
            guard("inputControllerWillClose", (), || {
                // Field order in Engine closes the session after the composition is dropped.
                let engine = self.ivars().engine.borrow_mut().take();
                drop(engine);
                self.ivars().surface.borrow_mut().take();
            });
            unsafe {
                let _: () = msg_send![super(self), inputControllerWillClose];
            }
        }
    }
);

impl Controller {
    /// Creates this client's surface and engine. The session opens on the first key.
    fn attach(&self, client: &AnyObject) {
        let Some(app) = app() else {
            log(LogLevel::Warn, "initWithServer: server state missing");
            return;
        };
        // SAFETY: `client` is a live Objective-C object IMK passed in; retaining it keeps it alive as long as the controller.
        let client: Retained<AnyObject> =
            unsafe { Retained::retain(client as *const AnyObject as *mut AnyObject) }
                .expect("non-null client");
        let surface = Rc::new(ClientSurface::new(client, app.candidates.clone()));
        let key = self as *const Self as usize;
        let engine = Engine::new(
            key,
            &app.client,
            surface.clone(),
            app.main.clone(),
            app.log.clone(),
            Rc::new(CoreAudio),
            UiClient::shared(super::FRONTEND_ID),
        );
        *self.ivars().surface.borrow_mut() = Some(surface);
        *self.ivars().engine.borrow_mut() = Some(engine);
    }
}

/// Registers the controller class with the Objective-C runtime. Must run before `IMKServer` is created, which looks it up by name.
pub fn register_class() {
    let name = Controller::class().name().to_string_lossy();
    debug_assert_eq!(
        name,
        super::CONTROLLER_CLASS,
        "Info.plist InputMethodServerControllerClass must name this class"
    );
}

/// The items shown under Pinshuo in the system input menu.
fn input_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), ns_string!("打开设置…"), Some(sel!(openSettings:)), ns_string!(""))
    };
    menu.addItem(&item);
    menu
}
