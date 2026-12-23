//! `PinshuoInputController`: the `IMKInputController` subclass IMK creates for each client, holding that client's [`Engine`].
//!
//! Keys arrive through `inputText:key:modifiers:client:` (IMK's "unpacked" key events: the characters, the key code and the modifier flags of a
//! key-down). Every entry point runs inside [`guard`], so a panic in Pinshuo hands the key back instead of aborting the server.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, ClassType, DefinedClass};
use objc2_foundation::{NSArray, NSAttributedString, NSInteger, NSObject, NSString, NSUInteger};
use objc2_input_method_kit::{IMKInputController, IMKServer};
use pinshuo_macos_logic::engine::{Engine, LogLevel};
use pinshuo_macos_logic::keys::MacKey;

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

        #[unsafe(method(inputText:key:modifiers:client:))]
        fn input_text(&self, string: Option<&NSString>, key_code: NSInteger, flags: NSUInteger, _sender: Option<&AnyObject>) -> bool {
            guard("inputText", false, || {
                let characters = string.map(|s| s.to_string()).unwrap_or_default();
                let key = MacKey::new(key_code as u16, &characters, flags as u64);
                self.ivars().engine.borrow().as_ref().is_some_and(|engine| engine.key_down(&key))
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
        );
        *self.ivars().surface.borrow_mut() = Some(surface);
        *self.ivars().engine.borrow_mut() = Some(engine);
    }
}

/// Makes sure the class is registered with the Objective-C runtime before IMK looks it up by name.
/// Registers the controller class with the Objective-C runtime before IMK looks it up by name.
pub fn register_class() {
    let name = Controller::class().name().to_string_lossy();
    debug_assert_eq!(
        name,
        super::CONTROLLER_CLASS,
        "Info.plist InputMethodServerControllerClass must name this class"
    );
}
