//! Native macOS Menu Bar (`SpongeBob SquarePants Typing`, `View`, `Window`) built via AppKit.

use std::cell::RefCell;
use std::sync::OnceLock;

use objc2::mutability::MainThreadOnly;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{declare_class, msg_send_id, sel, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu,
    NSMenuItem,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSString};

use crate::metal_renderer::UpscaleMode;

#[derive(Debug, Clone, Copy)]
pub enum MenuAction {
    SetFilter(UpscaleMode),
    CycleFilter,
    ToggleFullscreen,
    ImportGameData,
    SaveUserGuide,
    QuitApp,
}

static MENU_DISPATCH: OnceLock<Box<dyn Fn(MenuAction) + Send + Sync>> = OnceLock::new();

declare_class!(
    struct SptMenuTarget;

    unsafe impl ClassType for SptMenuTarget {
        type Super = NSObject;
        type Mutability = MainThreadOnly;
        const NAME: &'static str = "SptMenuTarget";
    }

    impl DeclaredClass for SptMenuTarget {}

    unsafe impl SptMenuTarget {
        #[method(selectCartoonHd:)]
        fn select_cartoon_hd(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::SetFilter(UpscaleMode::CartoonHd));
            }
        }

        #[method(selectBicubic:)]
        fn select_bicubic(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::SetFilter(UpscaleMode::Bicubic));
            }
        }

        #[method(selectSharpPixel:)]
        fn select_sharp_pixel(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::SetFilter(UpscaleMode::SharpPixel));
            }
        }

        #[method(cycleFilter:)]
        fn cycle_filter(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::CycleFilter);
            }
        }

        #[method(toggleFullscreen:)]
        fn toggle_fullscreen(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::ToggleFullscreen);
            }
        }

        #[method(importGameData:)]
        fn import_game_data(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::ImportGameData);
            }
        }

        #[method(saveUserGuide:)]
        fn save_user_guide(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::SaveUserGuide);
            }
        }

        #[method(quitApp:)]
        fn quit_app(&self, _sender: Option<&AnyObject>) {
            if let Some(cb) = MENU_DISPATCH.get() {
                cb(MenuAction::QuitApp);
            }
        }
    }
);

struct MenuHandles {
    _target: Retained<SptMenuTarget>,
    item_cartoon_hd: Retained<NSMenuItem>,
    item_bicubic: Retained<NSMenuItem>,
    item_sharp_pixel: Retained<NSMenuItem>,
}

thread_local! {
    static MENU_HANDLES: RefCell<Option<MenuHandles>> = const { RefCell::new(None) };
}

/// Install the native macOS menu bar on the main AppKit thread.
pub fn install_menu_bar<F: Fn(MenuAction) + Send + Sync + 'static>(
    initial_mode: UpscaleMode,
    on_action: F,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let _ = MENU_DISPATCH.set(Box::new(on_action));

    unsafe {
        let target: Retained<SptMenuTarget> = msg_send_id![mtm.alloc::<SptMenuTarget>(), init];
        let target_obj: &AnyObject = &target;

        let menubar = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(""));

        // --- App Menu ("SpongeBob SquarePants Typing") ---
        let app_menu_item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("SpongeBob SquarePants Typing"),
            None,
            &NSString::from_str(""),
        );
        let app_menu = NSMenu::initWithTitle(
            mtm.alloc(),
            &NSString::from_str("SpongeBob SquarePants Typing"),
        );
        app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("About SpongeBob SquarePants Typing"),
            Some(sel!(orderFrontStandardAboutPanel:)),
            &NSString::from_str(""),
        );
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        let import_item = app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Import Game Disc / ISO…"),
            Some(sel!(importGameData:)),
            &NSString::from_str("o"),
        );
        import_item.setTarget(Some(target_obj));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Hide SpongeBob SquarePants Typing"),
            Some(sel!(hide:)),
            &NSString::from_str("h"),
        );
        let hide_others = app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Hide Others"),
            Some(sel!(hideOtherApplications:)),
            &NSString::from_str("h"),
        );
        hide_others.setKeyEquivalentModifierMask(
            NSEventModifierFlags::NSEventModifierFlagCommand
                | NSEventModifierFlags::NSEventModifierFlagOption,
        );
        app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Show All"),
            Some(sel!(unhideAllApplications:)),
            &NSString::from_str(""),
        );
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit_item = app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Quit SpongeBob SquarePants Typing"),
            Some(sel!(quitApp:)),
            &NSString::from_str("q"),
        );
        quit_item.setTarget(Some(target_obj));
        menubar.addItem(&app_menu_item);
        menubar.setSubmenu_forItem(Some(&app_menu), &app_menu_item);

        // --- View Menu ---
        let view_menu_item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("View"),
            None,
            &NSString::from_str(""),
        );
        let view_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("View"));

        let item_cartoon_hd = view_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Metal Cartoon HD (Bicubic + CAS)"),
            Some(sel!(selectCartoonHd:)),
            &NSString::from_str(""),
        );
        item_cartoon_hd.setTarget(Some(target_obj));

        let item_bicubic = view_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Metal Smooth Bicubic"),
            Some(sel!(selectBicubic:)),
            &NSString::from_str(""),
        );
        item_bicubic.setTarget(Some(target_obj));

        let item_sharp_pixel = view_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Metal Sharp Pixel"),
            Some(sel!(selectSharpPixel:)),
            &NSString::from_str(""),
        );
        item_sharp_pixel.setTarget(Some(target_obj));

        view_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let cycle_item = view_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Cycle Upscale Filter"),
            Some(sel!(cycleFilter:)),
            &NSString::from_str("u"),
        );
        cycle_item.setTarget(Some(target_obj));

        let fs_item = view_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Toggle Fullscreen"),
            Some(sel!(toggleFullscreen:)),
            &NSString::from_str("f"),
        );
        fs_item.setTarget(Some(target_obj));

        menubar.addItem(&view_menu_item);
        menubar.setSubmenu_forItem(Some(&view_menu), &view_menu_item);

        // --- Window Menu ---
        let window_menu_item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Window"),
            None,
            &NSString::from_str(""),
        );
        let window_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Window"));
        window_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Minimize"),
            Some(sel!(performMiniaturize:)),
            &NSString::from_str("m"),
        );
        window_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Zoom"),
            Some(sel!(performZoom:)),
            &NSString::from_str(""),
        );
        menubar.addItem(&window_menu_item);
        menubar.setSubmenu_forItem(Some(&window_menu), &window_menu_item);

        // --- Help Menu ---
        let help_menu_item = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Help"),
            None,
            &NSString::from_str(""),
        );
        let help_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Help"));
        let save_guide_item = help_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Save User's Guide PDF…"),
            Some(sel!(saveUserGuide:)),
            &NSString::from_str(""),
        );
        save_guide_item.setTarget(Some(target_obj));
        menubar.addItem(&help_menu_item);
        menubar.setSubmenu_forItem(Some(&help_menu), &help_menu_item);

        let app = NSApplication::sharedApplication(mtm);
        app.setMainMenu(Some(&menubar));
        app.setWindowsMenu(Some(&window_menu));
        app.setHelpMenu(Some(&help_menu));

        MENU_HANDLES.with(|slot| {
            *slot.borrow_mut() = Some(MenuHandles {
                _target: target,
                item_cartoon_hd,
                item_bicubic,
                item_sharp_pixel,
            });
        });
    }

    update_filter_checkmarks(initial_mode);
}

/// Sync the active checkmark in the macOS `View` menu with the current Metal upscale mode.
pub fn update_filter_checkmarks(mode: UpscaleMode) {
    MENU_HANDLES.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            unsafe {
                h.item_cartoon_hd.setState(if mode == UpscaleMode::CartoonHd {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                h.item_bicubic.setState(if mode == UpscaleMode::Bicubic {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                h.item_sharp_pixel.setState(if mode == UpscaleMode::SharpPixel {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
            }
        }
    });
}
