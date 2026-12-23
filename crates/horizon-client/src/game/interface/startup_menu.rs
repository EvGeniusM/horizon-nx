//! The interactive title before world resources exist. Uses only the menu
//! atlas/panorama; transfers the actual screen and queued entry to Game. A
//! controller works on it from its first frame (`poll_title_pad`).
use super::event_loop::EventLoopCtl;
use super::key_focus::{self, Act};
use super::*;
use horizon_client::{
    clipboard::{self, AppendSelection, SystemClipboard},
    gamepad::{self, Button},
    options_ui::{Event, OptionsUi, Page},
    widgets::{self, Kind, Target},
};
use winit::{event::KeyEvent, keyboard::ModifiersState};

#[derive(Default)]
pub(super) struct StartupMenu {
    title: Option<Title>,
    options: OptionsUi,
    options_open: bool,
    /// The credits from Credits & Attribution, and their last frame.
    win: Option<(horizon_client::win_screen::WinScreen, Instant)>,
    root: PathBuf,
    cursor: (f32, f32),
    pointer: (f64, f64),
    modifiers: ModifiersState,
    physical_keys: HashSet<KeyCode>,
    dragging: bool,
    clipboard: SystemClipboard,
    selection: AppendSelection,
    /// Narrator candidate, admitted only once Game can supply a ClientHost.
    pending_narrator_toast: Option<horizon_client::toasts::SystemToast>,
    /// The screens' narration, handed to the game with the title (which
    /// stays the screen already opened).
    narration: horizon_client::screen_narrator::ScreenNarrator,
    /// Frames drawn, for `widgets::end_frame`.
    frames: u64,
    /// The keyboard's focus (`key_focus`: Tab, the arrows, Enter); the
    /// pointer sits on it, as in the game.
    key_focus: Option<Target>,
    /// The focused slider's arrows change its value (`canChangeValue`).
    key_slider_edit: bool,
    /// What the last click landed on, for the next Tab or arrow.
    key_origin: Option<[f32; 4]>,
    /// The focused slider being nudged and where the keyboard put its handle.
    key_nudge: Option<([f32; 4], f32)>,
    /// A click the keyboard sends is being handled.
    key_synthetic: bool,
    /// The screen the keyboard's focus is on (`key_screen`).
    key_screen: u64,
    /// The screen (`Self::key_screen`) the title's click focus belongs to:
    /// another one in front drops it, as `Gui.setScreen` drops the focus of
    /// the screen it leaves (`Screen.clearFocus`).
    focus_screen: u64,
    pub pending: Option<PendingWorldEntry>,
    pub reload_packs: bool,
    pub perf: horizon_client::telemetry::Session,
    /// The controllers, opened with the title so they work from its first
    /// frame, and handed to `Game` with the screen.
    pads: super::pad::Pads,
    /// Where the pad is on the title.
    nav: TitleNav,
    /// Browse mods' worker (`mod_browser`).
    mod_jobs: super::mod_browser::Jobs,
}

/// `QuickPlay.joinMultiplayerWorld`: an address the server list lacks is saved
/// first, as a hidden entry, so the server's resource pack answer is kept.
fn quick_play_server(saves: &std::path::Path, address: &str, name: String) -> PendingWorldEntry {
    horizon_client::multiplayer::remember_direct_join(saves, address);
    PendingWorldEntry::Server {
        address: address.to_owned(),
        name,
        cookies: None,
        lan: false,
        realm: false,
    }
}

impl StartupMenu {
    pub fn new(options: &Options, pack_error: Option<&str>) -> Result<Self> {
        let pending = if let Some(address) = &options.server {
            Some(quick_play_server(
                &super::server_packs::saves(),
                address,
                options.player_name(),
            ))
        } else {
            options
                .world
                .as_ref()
                .map(|folder| PendingWorldEntry::Local {
                    folder: folder.clone(),
                    name: None,
                    seed: Some(options.seed),
                    creative: options.creative,
                    create: None,
                    existing_only: false,
                })
        };
        let mut menu = Self {
            pending,
            ..Default::default()
        };
        menu.root = options.resources.clone();
        if let Some(error) = pack_error {
            menu.options.open_at(false, Page::Packs);
            menu.options.resource_error = Some(error.to_owned());
            menu.options_open = true;
        }
        Ok(menu)
    }

    pub(super) fn set_root(
        &mut self,
        root: PathBuf,
        settings: &Settings,
        additional_data: Arc<[Arc<horizon_client::datapack::DataPack>]>,
        splashes: &str,
    ) {
        horizon_client::ui::load_metadata(
            &horizon_assets::resource_source::ResourceSource::directory(root.to_path_buf()),
        );
        horizon_client::lang::set(horizon_client::lang::Language::load(
            &[&horizon_assets::resource_source::ResourceSource::directory(
                root.clone(),
            )],
            &settings.language,
        ));
        self.root = root;
        if self.title.is_none() {
            let mut title = Title::new(
                std::env::current_dir().unwrap_or_default().join("saves"),
                &self.root,
                splashes,
            );
            title.last_server = settings.file.string("lastServer");
            title.skip_multiplayer_warning = settings.file.bool("skipMultiplayerWarning");
            title.anticheat_warning_seen = settings.extras.anticheat_warning_ack;
            // Gui.addInitialScreens: the accessibility onboarding comes first.
            if settings.file.bool("onboardAccessibility") {
                title.start_onboarding();
            }
            self.title = Some(title);
        }
        if let Some(title) = &mut self.title {
            title.set_additional_data_packs(additional_data);
        }
    }

    pub(super) fn handoff(&mut self, game: &mut Game<'_>) {
        let registry = Arc::new(crate::game::api_values::game_rule_registry());
        if let Some(PendingWorldEntry::Local {
            create: Some(options),
            ..
        }) = &mut self.pending
        {
            options.rules.rebind_registry(registry.clone());
        }
        if let Some(title) = &mut self.title {
            title.set_rule_registry(registry);
        }
        // The startup menu's title is the game's from here: its hooks fire now.
        match self.title.take() {
            Some(title) => {
                let title = title.with_user(|| game.options.player_name());
                game.show_title_with_registry(title);
            }
            None => game.title = None,
        }
        game.pending_entry = self.pending.take();
        game.perf = std::mem::take(&mut self.perf);
        game.mod_jobs = std::mem::take(&mut self.mod_jobs);
        game.cursor = self.cursor;
        game.modifiers = self.modifiers;
        game.physical_keys = std::mem::take(&mut self.physical_keys);
        game.clipboard = std::mem::take(&mut self.clipboard);
        game.text_selection = std::mem::take(&mut self.selection);
        game.pad = std::mem::take(&mut self.pads);
        game.narrator_toast = self
            .pending_narrator_toast
            .take()
            .and_then(|toast| game.add_system_toast(toast));
        game.narration = std::mem::take(&mut self.narration);
        // Preserve an existing resource-error screen opened by start_game.
        if self.options_open {
            let resource_error = game.ui.options.resource_error.take();
            game.ui.options = std::mem::take(&mut self.options);
            game.ui.options.resource_error =
                game.ui.options.resource_error.take().or(resource_error);
            game.set_screen(Screen::Options);
            game.options_from_title = true;
            game.dragging = self.dragging;
        }
        game.pad
            .menu
            .carry(self.nav.focus, self.nav.pos, self.nav.os_hidden);
        if let Some(focus) = self.key_focus.take() {
            game.key_focus_adopt(focus, self.key_slider_edit);
        }
    }

    /// After a frame is drawn: its widgets become the last frame's, and the
    /// open screen's narration reads them (`Gui.update`'s
    /// `handleDelayedNarration`). `gui` is the GUI size.
    pub(super) fn frame_drawn(&mut self, gui: (f32, f32)) {
        self.frames += 1;
        horizon_client::widgets::end_frame(self.frames);
        // The keyboard's focus follows its widget, or starts again on a new
        // screen.
        if let Some(focus) = self.key_focus {
            let targets = key_focus::keyboard_targets(
                key_focus::on_screen(key_focus::drawn_targets(), gui),
                false,
            );
            let screen = self.key_screen();
            self.key_focus = if screen == self.key_screen {
                key_focus::follow(focus, &targets)
            } else {
                // Screen.setInitialFocus: a forward Tab from nothing.
                self.key_screen = screen;
                key_focus::tab_step(&targets, None, true).map(|i| targets[i])
            };
            if let Some(now) = self.key_focus
                && now.rect != focus.rect
            {
                self.cursor = now.center();
                self.key_nudge = None;
            }
        }
        self.narration
            .frame(gui, self.cursor, self.key_focus.map(|t| t.rect));
    }

    /// Which screen is open, as far as the keyboard's focus cares.
    fn key_screen(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (self.options_open, self.win.is_some()).hash(&mut hasher);
        std::mem::discriminant(&self.options.page()).hash(&mut hasher);
        self.title.as_ref().map(Title::screen_key).hash(&mut hasher);
        hasher.finish()
    }

    /// The keyboard lets go of the focus (the real mouse is used): it stays
    /// where the next Tab or arrow goes on from. Whether it had it.
    fn key_focus_release(&mut self) -> bool {
        let Some(focus) = self.key_focus.take() else {
            return false;
        };
        self.key_origin = Some(focus.rect);
        self.key_nudge = None;
        true
    }

    fn queue_entry(&mut self, action: Action, player_name: String) {
        let entry = match action {
            Action::Play { folder } => PendingWorldEntry::Local {
                folder,
                name: None,
                seed: None,
                creative: false,
                create: None,
                existing_only: true,
            },
            Action::Create {
                folder,
                name,
                seed,
                creative,
                options,
            } => PendingWorldEntry::Local {
                folder,
                name: Some(name),
                seed,
                creative,
                create: Some(Box::new(options)),
                existing_only: false,
            },
            Action::Connect {
                address,
                lan,
                realm,
            } => PendingWorldEntry::Server {
                address,
                name: player_name,
                cookies: None,
                lan,
                realm,
            },
            _ => return,
        };
        self.pending = Some(entry);
        self.perf.world_opening();
    }

    /// Whether what is waiting needs the game: a world to open, or Create New World's read of
    /// the world generation data (`title.preparing`), which only `Game::poll_world_creation`
    /// runs. The menu has no registry or data packs for it, so the title would stay on
    /// "Preparing for world creation..." for good.
    pub(super) fn needs_game(&self) -> bool {
        self.pending.is_some() || self.title.as_ref().is_some_and(Title::preparing)
    }

    fn shortcut(&mut self, event: &KeyEvent) -> Option<clipboard::EditShortcut> {
        let edit = if cfg!(target_os = "macos") {
            self.modifiers.super_key()
        } else {
            self.modifiers.control_key()
        };
        clipboard::edit_shortcut(
            clipboard::shortcut_letter(&event.logical_key, event.physical_key),
            edit,
            self.modifiers.shift_key(),
            self.modifiers.alt_key(),
        )
    }

    /// `Screen.keyPressed` on the title screens: the action a key starts (Enter confirms, see `confirm_key` in title.rs).
    fn title_key(&mut self, event: &KeyEvent, viewport: (f32, f32)) -> Action {
        let shortcut = self.shortcut(event);
        let Some(title) = &mut self.title else {
            return Action::None;
        };
        if let Some(shortcut) = shortcut {
            if title.has_caret_field() {
                title.field_shortcut(shortcut, &mut self.clipboard);
            } else if let Some((id, value, max)) = title.focused_field()
                && self
                    .selection
                    .apply(id, value, shortcut, &mut self.clipboard, |v, t| {
                        clipboard::append_limited(v, t, max)
                    })
            {
                title.search_changed();
            }
            return Action::None;
        }
        // `TabNavigationBar.keyPressed` comes before the open tab's own
        // widgets: Ctrl plus a digit or Tab picks a tab instead of reaching
        // them.
        let ctrl = if cfg!(target_os = "macos") {
            self.modifiers.super_key()
        } else {
            self.modifiers.control_key()
        };
        if let PhysicalKey::Code(key) = event.physical_key
            && title
                .tab_bar_key(key, ctrl, self.modifiers.shift_key())
                .is_some()
        {
            return Action::None;
        }
        match event.physical_key {
            PhysicalKey::Code(KeyCode::Escape) => title.escape(),
            PhysicalKey::Code(KeyCode::F5) => title.refresh_servers(),
            PhysicalKey::Code(key) if title.page_missing_mods(key, viewport) => {}
            PhysicalKey::Code(KeyCode::Tab) => {
                title.tab_dir(self.modifiers.shift_key(), viewport);
            }
            PhysicalKey::Code(KeyCode::Enter | KeyCode::NumpadEnter) => {
                return title.confirm_key_size(viewport).0;
            }
            PhysicalKey::Code(KeyCode::Space)
                if !title.has_caret_field()
                    && (title.list_focused() || title.focused_button.is_some()) =>
            {
                return title.confirm_key_size(viewport).0;
            }
            PhysicalKey::Code(
                key @ (KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::ArrowLeft
                | KeyCode::ArrowRight
                | KeyCode::Home
                | KeyCode::End),
            ) if title.has_caret_field() => {
                title.field_key(
                    key,
                    self.modifiers.control_key(),
                    self.modifiers.shift_key(),
                );
            }
            PhysicalKey::Code(
                key @ (KeyCode::ArrowLeft
                | KeyCode::ArrowRight
                | KeyCode::ArrowUp
                | KeyCode::ArrowDown),
            ) => {
                title.arrow_key(key, viewport, self.modifiers.shift_key());
            }
            _ => {
                let cleared = !title.has_caret_field()
                    && title
                        .focused_field()
                        .is_some_and(|(id, value, _)| self.selection.take(id, value));
                if cleared {
                    title.search_changed();
                }
                if event.physical_key == PhysicalKey::Code(KeyCode::Backspace) {
                    if !cleared {
                        title.backspace();
                    }
                } else if let Some(text) = &event.text {
                    title.type_text(text);
                }
            }
        }
        Action::None
    }
}

/// A panic's message: its `&str` or `String` payload.
pub(super) fn panic_text(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Box<dyn Any>")
}

/// Where the pad is on the startup title: focus navigation, as the game's pad
/// menus do it in focus mode (`pad_menu.rs`); the title has no pointer mode of
/// its own.
#[derive(Default)]
struct TitleNav {
    /// The focused target as last drawn; None until the pad is used.
    focus: Option<Target>,
    /// Where the pad put the pointer (GUI pixels); a mouse or a touch
    /// elsewhere takes it back.
    pos: Option<(f32, f32)>,
    /// The OS pointer is hidden while the pad drives.
    os_hidden: bool,
    last_poll: Option<Instant>,
    /// The held direction, when it last stepped, and whether it repeats yet.
    repeat: Option<(Button, Instant, bool)>,
    /// Steps since the held direction went down (sliders speed up).
    repeats: u32,
    /// The left stick's step direction last poll.
    stick: Option<Button>,
    wheel: [f32; 2],
    /// The focused slider being nudged and where the pad put its handle.
    nudge: Option<(gamepad::Rect, f32)>,
    /// A step that ran off the visible rows of a list, which was scrolled:
    /// it goes on once the next frame is drawn.
    pending: Option<TitlePending>,
}

struct TitlePending {
    button: Button,
    from: gamepad::Rect,
    generation: u64,
    before: Vec<gamepad::Rect>,
}

/// A controller on the startup title, from its first frame: the pads open with
/// the title, the D-pad or the left stick moves focus between the widgets it
/// draws (vanilla's arrow-key step), A presses, B goes back, the bumpers switch
/// tabs, the right stick scrolls, and A on a text field opens the Switch's
/// keyboard there. It feeds `menu_event` the pointer events a mouse sends, as
/// the game's pad menus feed `window_event`, and the pads and the focus go to
/// `Game` with the screen (`StartupMenu::handoff`).
impl Loading {
    /// Once per loop iteration while loading.
    pub(super) fn poll_title_pad(&mut self, event_loop: &ActiveEventLoop) {
        if !self.settings.controller.enabled {
            return;
        }
        let edges = self.menu.pads.poll_title(&self.settings.controller);
        let now = Instant::now();
        let seconds = self
            .menu
            .nav
            .last_poll
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32().min(0.05));
        self.menu.nav.last_poll = Some(now);
        if self.gui.is_none() || self.menu.win.is_some() {
            return;
        }
        #[cfg(target_os = "horizon")]
        if self.menu.pads.menu.osk.is_some() {
            for (button, down) in edges {
                if down {
                    self.title_keyboard_button(button);
                }
            }
            return;
        }
        // A world on its way: B cancels it, as Escape does.
        if self.menu.pending.is_some() {
            if edges
                .iter()
                .any(|&(b, down)| down && matches!(b, Button::East | Button::Start))
            {
                self.menu.pending = None;
                self.menu.perf.cancel_world_opening();
            }
            return;
        }
        // A mouse move or a touch takes the pointer back.
        if let Some(at) = self.menu.nav.pos
            && ((at.0 - self.menu.cursor.0).abs() > 0.5 || (at.1 - self.menu.cursor.1).abs() > 0.5)
        {
            self.menu.nav.pos = None;
            self.menu.nav.focus = None;
            self.menu.nav.pending = None;
            self.title_show_os_pointer(true);
        }
        let (move_deadzone, look_deadzone, scroll_speed, repeat_delay, repeat_interval) = (
            self.settings.controller.move_deadzone,
            self.settings.controller.look_deadzone,
            self.settings.controller.scroll_speed,
            self.settings.controller.repeat_delay,
            self.settings.controller.repeat_interval,
        );
        let state = self.menu.pads.state;
        let dir = gamepad::stick_direction_held(
            gamepad::radial(state.left, move_deadzone),
            super::pad_menu::STICK_STEP,
            self.menu.nav.stick,
        );
        let scroll = gamepad::radial(state.right, look_deadzone);
        if scroll == [0.0, 0.0] {
            self.menu.nav.wheel = [0.0; 2];
        }
        if edges.is_empty()
            && dir == self.menu.nav.stick
            && scroll == [0.0, 0.0]
            && self.menu.nav.focus.is_none()
            && self.menu.nav.pending.is_none()
            && self.menu.nav.repeat.is_none()
        {
            return;
        }
        let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
        let targets = key_focus::on_screen(key_focus::drawn_targets(), (batch.width, batch.height));
        self.title_follow_focus(event_loop, &targets);
        for (button, down) in edges {
            self.title_pad_button(event_loop, button, down, &targets);
        }
        if dir != self.menu.nav.stick {
            if let Some((b, ..)) = self.menu.nav.repeat
                && Some(b) == self.menu.nav.stick
            {
                self.menu.nav.repeat = None;
            }
            self.menu.nav.stick = dir;
            if let Some(button) = dir {
                self.menu.nav.repeats = 0;
                self.title_step(event_loop, button, &targets);
                self.menu.nav.repeat = Some((button, now, false));
            }
        }
        // The right stick scrolls.
        let wheel = &mut self.menu.nav.wheel;
        wheel[0] += scroll[0] * scroll_speed * seconds;
        wheel[1] += scroll[1] * scroll_speed * seconds;
        let lines = [wheel[0].trunc(), wheel[1].trunc()];
        if lines != [0.0, 0.0] {
            wheel[0] -= lines[0];
            wheel[1] -= lines[1];
            // Stick right scrolls right: the wheel's x runs the other way.
            self.title_event(event_loop, super::pad_menu::wheel(-lines[0], lines[1]));
        }
        // A held direction repeats.
        if let Some((button, since, repeating)) = self.menu.nav.repeat {
            let wait = if repeating {
                repeat_interval
            } else {
                repeat_delay
            };
            if now.duration_since(since).as_secs_f32() >= wait {
                self.menu.nav.repeat = Some((button, now, true));
                self.menu.nav.repeats = self.menu.nav.repeats.saturating_add(1);
                self.title_step(event_loop, button, &targets);
            }
        }
    }

    fn title_pad_button(
        &mut self,
        event_loop: &ActiveEventLoop,
        button: Button,
        down: bool,
        targets: &[Target],
    ) {
        if !down {
            if self.menu.nav.repeat.is_some_and(|r| r.0 == button) {
                self.menu.nav.repeat = None;
            }
            return;
        }
        if self.menu.options_open
            && let Some(changed) = self
                .menu
                .options
                .capture_pad_binding(&mut self.settings, button)
        {
            if changed {
                self.menu_option_events(vec![Event::Changed]);
            }
            return;
        }
        match button {
            Button::East | Button::Start => self.title_back(),
            Button::South => match self.menu.nav.focus {
                // The first press shows where focus is.
                None => self.title_focus_first(event_loop, targets),
                Some(focus) => match focus.kind {
                    // A click would jump the handle; left/right move it.
                    Kind::Slider { .. } => {}
                    Kind::Field => {
                        self.title_click(event_loop, focus.center());
                        self.title_keyboard();
                    }
                    _ => self.title_click(event_loop, focus.center()),
                },
            },
            Button::DPadUp | Button::DPadDown | Button::DPadLeft | Button::DPadRight => {
                self.menu.nav.repeats = 0;
                self.title_step(event_loop, button, targets);
                self.menu.nav.repeat = Some((button, Instant::now(), false));
            }
            Button::LeftBumper | Button::RightBumper => {
                self.title_tab(event_loop, button == Button::RightBumper, targets);
            }
            _ => {}
        }
    }

    /// B and Start: what Escape does on the title.
    fn title_back(&mut self) {
        if self.menu.options_open {
            if let Some(gui) = &self.gui {
                let events =
                    self.menu
                        .options
                        .key(&mut self.settings, &gui.atlas, KeyCode::Escape, None);
                self.menu_option_events(events);
            }
        } else if let Some(title) = &mut self.menu.title {
            title.escape();
            self.save_menu_address();
        }
    }

    /// Open the selected Switch keyboard for the focused field. Elsewhere the
    /// field takes focus for a physical keyboard.
    fn title_keyboard(&mut self) {
        #[cfg(target_os = "horizon")]
        {
            use horizon_client::clipboard::EditShortcut::SelectAll;
            if !gamepad::switch_keyboard(self.settings.controller.keyboard) {
                self.menu.pads.menu.osk = Some(horizon_client::osk::Keyboard::new(false, false));
                self.menu.nav.repeat = None;
                return;
            }
            if self.menu.options_open {
                if let Some(text) = horizon_nx::software_keyboard("")
                    && let Some(gui) = &self.gui
                {
                    self.menu.options.type_text(&gui.atlas, &text);
                }
                return;
            }
            let Some(title) = self.menu.title.as_mut() else {
                return;
            };
            let Some((_, value, _)) = title.focused_field() else {
                return;
            };
            let Some(text) = horizon_nx::software_keyboard(value) else {
                return;
            };
            title.field_shortcut(SelectAll, &mut self.menu.clipboard);
            if text.is_empty() {
                title.backspace();
            } else {
                title.type_text(&text);
            }
            self.save_menu_address();
        }
    }

    #[cfg(target_os = "horizon")]
    fn title_keyboard_button(&mut self, button: Button) {
        use horizon_client::osk::Output;
        let Some(out) = self.menu.pads.menu.osk.as_mut().and_then(|osk| osk.button(button)) else {
            return;
        };
        if matches!(out, Output::Close | Output::Done | Output::Enter) {
            self.menu.pads.menu.osk = None;
        }
        if self.menu.options_open {
            let Some(gui) = &self.gui else { return };
            match out {
                Output::Text(text) => self.menu.options.type_text(&gui.atlas, &text),
                Output::Backspace | Output::Done | Output::Enter => {
                    let key = if out == Output::Backspace {
                        KeyCode::Backspace
                    } else {
                        KeyCode::Enter
                    };
                    let events = self.menu.options.key(&mut self.settings, &gui.atlas, key, None);
                    self.menu_option_events(events);
                }
                _ => {}
            }
        } else if let Some(title) = &mut self.menu.title {
            match out {
                Output::Text(text) => title.type_text(&text),
                Output::Backspace => title.backspace(),
                Output::Done | Output::Enter => {
                    title.confirm_edit();
                }
                _ => return,
            }
            self.save_menu_address();
        }
    }

    /// One step of the D-pad or the stick: focus moves (a focused slider's
    /// value moves left and right instead).
    fn title_step(&mut self, event_loop: &ActiveEventLoop, button: Button, targets: &[Target]) {
        let Some(focus) = self.menu.nav.focus else {
            self.title_focus_first(event_loop, targets);
            return;
        };
        if let Kind::Slider { value, track } = focus.kind
            && matches!(button, Button::DPadLeft | Button::DPadRight)
        {
            let from = match self.menu.nav.nudge {
                Some((rect, x)) if rect == focus.rect => x,
                _ => gamepad::slider_x(track, value),
            };
            let step = gamepad::slider_step(self.menu.nav.repeats);
            let x = (from
                + if button == Button::DPadLeft {
                    -step
                } else {
                    step
                })
            .clamp(track[0], track[0] + track[1]);
            self.menu.nav.nudge = Some((focus.rect, x));
            self.title_click(event_loop, (x, focus.center().1));
            return;
        }
        let rects: Vec<gamepad::Rect> = targets.iter().map(|t| t.rect).collect();
        #[cfg(feature = "switch-mods")]
        if self.menu.options_open
            && button == Button::DPadRight
            && let Some(to) = self.menu.options.mods_panel_focus(focus.rect)
            && let Some(target) = targets.iter().find(|t| t.rect == to)
        {
            self.title_focus_on(event_loop, *target);
            return;
        }
        let vertical = matches!(button, Button::DPadUp | Button::DPadDown);
        let step = if vertical {
            gamepad::focus_step_strict(focus.rect, button, &rects)
        } else {
            gamepad::focus_step_rect(focus.rect, button, &rects)
        };
        match step {
            Some(i) => self.title_focus_on(event_loop, targets[i]),
            // Off the visible rows of a list: scroll it and go on next frame.
            None if vertical => {
                let up = button == Button::DPadUp;
                self.title_event(
                    event_loop,
                    super::pad_menu::wheel(0.0, if up { 1.0 } else { -1.0 }),
                );
                self.menu.nav.pending = Some(TitlePending {
                    button,
                    from: focus.rect,
                    generation: widgets::generation(),
                    before: rects,
                });
            }
            None => {}
        }
    }

    /// A bumper: the next or previous tab (world creation, the options).
    fn title_tab(&mut self, event_loop: &ActiveEventLoop, next: bool, targets: &[Target]) {
        let tabs: Vec<(gamepad::Rect, bool)> = targets
            .iter()
            .filter_map(|t| match t.kind {
                Kind::Tab(selected) => Some((t.rect, selected)),
                _ => None,
            })
            .collect();
        let Some(i) = gamepad::tab_step(&tabs, next) else {
            return;
        };
        let rect = tabs[i].0;
        self.title_click(event_loop, (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0));
        // The page changed under the old focus: start again on the new one.
        self.menu.nav.focus = Some(Target {
            rect,
            kind: Kind::Tab(true),
        });
    }

    /// Each poll: finish a step that scrolled a list, find the focused widget
    /// in the new frame (a screen changed: the first one), and keep the
    /// hidden pointer on it.
    fn title_follow_focus(&mut self, event_loop: &ActiveEventLoop, targets: &[Target]) {
        if self.menu.nav.focus.is_none() && self.menu.nav.pending.is_none() {
            return;
        }
        let rects: Vec<gamepad::Rect> = targets.iter().map(|t| t.rect).collect();
        if self
            .menu
            .nav
            .pending
            .as_ref()
            .is_some_and(|p| widgets::generation() > p.generation)
            && let Some(p) = self.menu.nav.pending.take()
        {
            // Go on from where the focused row moved, or take vanilla's vague
            // pass when nothing scrolled.
            let step = match gamepad::scroll_shift(&p.before, &rects, p.button == Button::DPadDown) {
                Some(dy) => {
                    let mut from = p.from;
                    from[1] += dy;
                    if let Some(i) = gamepad::refind(from, &rects, 2.0) {
                        self.menu.nav.focus = Some(targets[i]);
                    }
                    gamepad::focus_step_strict(from, p.button, &rects)
                }
                None => gamepad::focus_step_vague(p.from, p.button, &rects),
            };
            if let Some(i) = step {
                self.title_focus_on(event_loop, targets[i]);
                return;
            }
        }
        if self.menu.nav.pending.is_some() {
            return;
        }
        let Some(focus) = self.menu.nav.focus else {
            return;
        };
        let found = gamepad::refind(focus.rect, &rects, 12.0).map(|i| targets[i]);
        let Some(focus) = found.or_else(|| super::pad_menu::first_focus_target(targets)) else {
            return;
        };
        self.menu.nav.focus = Some(focus);
        let at = match self.menu.nav.nudge {
            Some((rect, x)) if rect == focus.rect => (x, focus.center().1),
            _ => focus.center(),
        };
        if (at.0 - self.menu.cursor.0).abs() > 0.5 || (at.1 - self.menu.cursor.1).abs() > 0.5 {
            self.title_pointer_to(event_loop, at);
        }
    }

    fn title_focus_first(&mut self, event_loop: &ActiveEventLoop, targets: &[Target]) {
        if let Some(target) = super::pad_menu::first_focus_target(targets) {
            self.title_focus_on(event_loop, target);
        }
    }

    fn title_focus_on(&mut self, event_loop: &ActiveEventLoop, target: Target) {
        self.menu.nav.focus = Some(target);
        self.menu.nav.pending = None;
        self.menu.nav.nudge = None;
        self.title_pointer_to(event_loop, target.center());
    }

    fn title_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        if let Err(error) = self.menu_event(event_loop, event) {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    /// A pointer move to `at` (GUI pixels), as the mouse sends it.
    fn title_pointer_to(&mut self, event_loop: &ActiveEventLoop, at: (f32, f32)) {
        let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
        self.title_event(event_loop, super::pad_menu::pointer_moved(&batch, at));
        // Read back what the menu made of it, so a real mouse move shows.
        self.menu.nav.pos = Some(self.menu.cursor);
        self.title_show_os_pointer(false);
    }

    /// A left click at `at`, the pointer staying there.
    fn title_click(&mut self, event_loop: &ActiveEventLoop, at: (f32, f32)) {
        self.title_pointer_to(event_loop, at);
        self.title_event(event_loop, super::pad_menu::pointer_button(false, true));
        self.title_event(event_loop, super::pad_menu::pointer_button(false, false));
    }

    fn title_show_os_pointer(&mut self, show: bool) {
        if self.menu.nav.os_hidden != show {
            return;
        }
        self.menu.nav.os_hidden = !show;
        if let Some(window) = &self.window {
            window.set_cursor_visible(show);
        }
    }
}

/// Each generation has its own channel and progress. Pack changes wait for the
/// old tail before starting another generation, including cache/global writes.
pub(super) fn spawn_loader(
    options: &Options,
    settings: &Settings,
    load_role: mods::LoadRole,
    vanilla_root: &std::path::Path,
    started: Instant,
    progress: &Progress,
) -> Result<(Receiver<LoaderMsg>, JoinHandle<()>)> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let settings = settings.clone();
    let vanilla_root = vanilla_root.to_path_buf();
    let mut mod_sources = options.mods.clone();
    mod_sources.capture_code_switches(&settings.mods.disabled);
    let world = launch_world(options).map(str::to_owned);
    let progress = progress.clone();
    let handle = horizon_guest_stack::builder()
        .name("resource-loader".into())
        .spawn(move || {
            {
                let _step = horizon_client::spans::startup::step("title.mod_catalog");
                let mut mods = horizon_client::mod_list::ModList::default();
                list_menu_mods(&mut mods, &mod_sources.selected);
                let _ = sender.send(LoaderMsg::ModCatalog(mods.installed, mods.info));
            }
            let mut pack_error = None;
            let root =
                packs::startup_root(&vanilla_root, &settings.resource_packs, &[], &mod_sources)
                    .or_else(|error| {
                        pack_error = Some(error.to_string());
                        mods::content_root(&vanilla_root, &mod_sources)
                    });
            let result = root
                .and_then(|root| {
                    load_resources(
                        root,
                        super::pack_finders::data_packs(&mod_sources),
                        world.as_deref(),
                        &vanilla_root,
                        &settings,
                        started,
                        true,
                        load_role,
                        &progress,
                        &mut |gui, root| {
                            let _ = sender.send(LoaderMsg::Ui(gui, root.to_path_buf()));
                        },
                    )
                })
                .map(|mut loaded| {
                    loaded.pack_error = loaded.pack_error.or(pack_error);
                    loaded
                })
                .map_err(|error| error.to_string());
            let _ = sender.send(LoaderMsg::Done(result));
        })?;
    Ok((receiver, handle))
}

impl Loading {
    pub(super) fn poll_menu_resources(&mut self) -> Result<()> {
        // Once `Done` arrived the generation is over: the caller may have taken
        // its result, and the finished loader's channel is closed.
        if self.loaded.is_none() && !self.delivered {
            loop {
                match self.receiver.try_recv() {
                    Ok(LoaderMsg::ModCatalog(installed, info)) => {
                        self.settings.mods.installed = installed;
                        self.settings.mods.info = info;
                    }
                    Ok(LoaderMsg::Ui(gui, root)) => self.set_ui(gui, root),
                    Ok(LoaderMsg::Done(result)) => {
                        self.loaded = Some(result);
                        self.delivered = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // The loader sends `Done` before it returns: it panicked.
                        let reason = match self.handle.take().map(JoinHandle::join) {
                            Some(Err(payload)) => panic_text(payload.as_ref()).to_owned(),
                            Some(Ok(())) => "it returned without a result".into(),
                            None => "no loader thread was running".into(),
                        };
                        return Err(
                            format!("resource loader stopped before finishing: {reason}").into(),
                        );
                    }
                }
            }
        }
        self.drive_menu_mod_browser();
        self.restart_menu_resources()
    }
    /// The startup menu's Browse mods, as `Game::drive_mod_browser`.
    fn drive_menu_mod_browser(&mut self) {
        use horizon_client::mod_browser::ProjectKind;

        let menu = &mut self.menu;
        let (installed, changed) = menu.mod_jobs.poll(
            &mut menu.options.mod_browser,
            &mut self.settings.mods,
            false,
        );
        if changed {
            menu.options.layout_changed();
        }
        match installed {
            Some(ProjectKind::Mod) => self.settings.save(&Game::options_path()),
            Some(ProjectKind::ResourcePack) => self.refresh_menu_pack_infos(),
            None => {}
        }
    }
    pub(super) fn apply_menu_settings(&mut self) {
        if let Some(renderer) = &mut self.renderer {
            renderer.gamma = self.settings.gamma;
            renderer.set_present_mode(self.settings.vsync, self.settings.horizon.present_mode);
        }

        super::narrator::sync(&self.settings);
        if let Some(gui) = &mut self.gui {
            gui.atlas.font.uniform = self.settings.force_unicode;
            gui.atlas.font.japanese = self.settings.japanese_glyphs;
        }
        if let Some(window) = self.window.clone() {
            let monitor = window
                .current_monitor()
                .or_else(|| window.primary_monitor());
            if let Some(modes) = self
                .video_modes
                .refresh(monitor, horizon_client::window::monitor_video_modes)
            {
                self.settings.video_modes = modes;
            }
            let preferred = self
                .settings
                .file
                .fullscreen_resolution
                .as_deref()
                .and_then(horizon_client::window::VideoMode::read);
            self.fullscreen.apply(
                &window,
                self.settings.fullscreen,
                self.settings.file.bool("exclusiveFullscreen"),
                preferred,
                false,
            );
        }
        self.update_menu_cursor();
    }

    fn update_menu_cursor(&mut self) {
        let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
        self.menu.cursor = (
            self.menu.pointer.0 as f32 / batch.scale,
            self.menu.pointer.1 as f32 / batch.scale,
        );
    }

    fn menu_size(&self) -> [u32; 2] {
        self.renderer
            .as_ref()
            .map_or([1280, 720], |r| [r.config.width, r.config.height])
    }

    fn save_menu_address(&mut self) {
        if self.menu.title.as_ref().is_some_and(|title| {
            title.last_server != self.settings.file.string("lastServer")
                || title.skip_multiplayer_warning
                    != self.settings.file.bool("skipMultiplayerWarning")
                || title.anticheat_warning_seen != self.settings.extras.anticheat_warning_ack
        }) {
            self.save_menu_settings();
        }
    }

    fn save_menu_settings(&mut self) {
        let _step = horizon_client::spans::startup::step("title.options.save");
        if let Some(title) = &self.menu.title {
            self.settings.file.set(
                "lastServer",
                horizon_client::options_file::V::Str(title.last_server.clone()),
            );
            self.settings.file.set(
                "skipMultiplayerWarning",
                horizon_client::options_file::V::Bool(title.skip_multiplayer_warning),
            );
            self.settings.extras.anticheat_warning_ack = title.anticheat_warning_seen;
        }
        self.settings.save(&Game::options_path());
    }

    fn open_menu_options(&mut self, page: Page) {
        let _step = horizon_client::spans::startup::step("title.options.open");
        self.menu.options.open_at(false, page);
        self.menu.options.languages.clear();
        self.menu.options.pack_infos.clear();
        self.menu.options.pack_selection = self.settings.resource_packs.clone();
        self.menu.options.pack_screen = None;
        self.menu.options_open = true;
        self.prepare_menu_option_page();
    }

    fn prepare_menu_option_page(&mut self) {
        match self.menu.options.page() {
            Page::Language if self.menu.options.languages.is_empty() => {
                let _step = horizon_client::spans::startup::step("title.options.languages");
                self.menu.options.languages = horizon_client::lang::available(&[
                    &horizon_assets::resource_source::ResourceSource::directory(
                        self.menu.root.clone(),
                    ),
                ]);
            }
            Page::Packs if self.menu.options.pack_infos.is_empty() => self.refresh_menu_pack_infos(),
            _ => {}
        }
    }

    fn refresh_menu_pack_infos(&mut self) {
        let _step = horizon_client::spans::startup::step("title.options.packs");
        let additional = self.options.as_ref().map_or_else(Vec::new, |options| {
            super::pack_finders::discover(mod_api::PackType::ClientResources, &options.mods)
        });
        let infos = packs::pack_infos(&self.vanilla_root, &[], &additional);
        self.menu.options.update_pack_infos(infos);
    }

    fn menu_option_events(&mut self, events: Vec<Event>) {
        if self.menu.options_open {
            self.prepare_menu_option_page();
        }
        for event in events {
            match event {
                // No world debug list exists before Game construction.
                Event::DebugEntriesChanged => {}
                Event::Changed => {
                    self.save_menu_settings();
                    self.settings.keys.sync_action_bindings();
                    self.apply_menu_settings();
                    #[cfg(target_os = "horizon")]
                    Game::apply_switch_clock_settings(&self.settings);
                }
                Event::SliderDrag => {
                    self.apply_menu_settings();
                }
                Event::Close if self.menu.options.resource_error.is_some() => {}
                Event::Close => {
                    self.menu.options_open = false;
                    self.menu.dragging = false;
                }
                Event::Language(code) => {
                    horizon_client::lang::set(horizon_client::lang::Language::load(
                        &[&horizon_assets::resource_source::ResourceSource::directory(
                            self.menu.root.clone(),
                        )],
                        &code,
                    ));
                    self.save_menu_settings();
                }
                Event::Packs(_) => {
                    self.save_menu_settings();
                    self.menu.reload_packs = true;
                }
                Event::PackOptions { entries, chosen } => {
                    packs::save_pack_options(&entries, chosen);
                    self.menu.options.pack_configs = packs::pack_configs(&self.vanilla_root);
                    self.menu.reload_packs = true;
                }
                Event::OpenPackFolder => {
                    let dir = packs::packs_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    packs::open_folder(&dir);
                }
                Event::ImportPacks(paths) => {
                    let additional = self.options.as_ref().map_or_else(Vec::new, |options| {
                        super::pack_finders::discover(
                            mod_api::PackType::ClientResources,
                            &options.mods,
                        )
                    });
                    packs::import_resource_packs(
                        &mut self.menu.options,
                        &self.vanilla_root,
                        &[],
                        &paths,
                        &additional,
                    );
                }
                Event::DownloadPack(i) => {
                    let dir = packs::packs_dir();
                    if let Some(screen) = &mut self.menu.options.pack_screen
                        && let Some(browser) = &mut screen.browser
                    {
                        browser.download(i, &dir, horizon_core::VANILLA_VERSION);
                    }
                }
                Event::DataPacks(ids) => {
                    let resources = self.vanilla_root.clone();
                    if let Some(title) = &mut self.menu.title {
                        title.offer_data_packs(&resources, ids);
                    }
                }
                Event::OpenDataPackFolder(dir) => {
                    let _ = std::fs::create_dir_all(&dir);
                    packs::open_folder(&dir);
                }
                Event::OpenModFolder => {
                    let dir = Game::game_dir().join(horizon_client::mod_list::DIR);
                    let _ = std::fs::create_dir_all(&dir);
                    packs::open_folder(&dir);
                }
                Event::ListMods => {
                    // The Options screen's Mods row pushes the page without the
                    // title's own scan; ask for it so the installed packages are
                    // listed, not just Minecraft and Horizon.
                    let selected = self
                        .options
                        .as_ref()
                        .map(|options| options.mods.selected.as_ref())
                        .unwrap_or_default();
                    list_menu_mods(&mut self.settings.mods, selected);
                }
                Event::BrowseMods => {
                    let ui = &mut self.menu.options.mod_browser;
                    self.menu.mod_jobs.browse(ui, Game::game_dir());
                }
                Event::InstallMod(id) => {
                    let ui = &mut self.menu.options.mod_browser;
                    self.menu.mod_jobs.install(ui, Game::game_dir(), id);
                }
                Event::OpenModPage(url) => packs::open_uri(&url),
                // The startup menu has no screen stack for ConfirmLinkScreen; the link opens
                // directly, as the menu's other links do.
                Event::OpenLink(url) => packs::open_uri(&url),
                Event::CopyText(text) => {
                    use horizon_client::clipboard::Clipboard;
                    self.menu.clipboard.set(&text);
                }
                Event::ListShaderPacks => {
                    let (key, _) = horizon_client::shader_pack_list::resolve(
                        &Game::shader_packs_dir(),
                        &self.settings.horizon.shader_pack,
                    );
                    if key != self.settings.horizon.shader_pack {
                        self.settings.horizon.shader_pack = key;
                        self.save_menu_settings();
                    }
                    self.settings.shader_packs =
                        horizon_client::shader_pack_list::scan(&Game::shader_packs_dir());
                }
                Event::ShaderPack => self.save_menu_settings(),
                Event::OpenShaderOptions => {
                    self.settings.shader_options = super::shader_packs::read_shader_options(
                        &self.settings.horizon.shader_pack,
                        &self.settings.language,
                        &horizon_shaders::Macros::standard(),
                    );
                }
                Event::ShaderOptions => {
                    if let Some(options) = self.settings.shader_options.take() {
                        super::shader_packs::write_shader_options(&options);
                    }
                }
                Event::NativePackOptions(i) => {
                    if let Some(pack) = self.settings.shader_packs.get(i) {
                        pack.save_values(&Game::shader_packs_dir());
                    }
                }
                Event::OpenShaderPackFolder => {
                    let dir = Game::shader_packs_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    packs::open_folder(&dir);
                }
                Event::Credits => {
                    if let Some(gui) = &self.gui {
                        let name = self.options.as_ref().map_or_else(
                            || horizon_client::offline_name::generate(0),
                            Options::player_name,
                        );
                        let screen = horizon_client::win_screen::WinScreen::new(
                            false,
                            &horizon_assets::resource_source::ResourceSource::directory(
                                self.menu.root.clone(),
                            ),
                            &name,
                            &gui.atlas.font,
                        );
                        self.menu.win = Some((screen, Instant::now()));
                    }
                }
                Event::Narrator => super::narrator::update_status(
                    self.settings.narrator(),
                    &mut self.menu.pending_narrator_toast,
                    Some,
                ),
                // The startup menu has no screen stack for ConfirmLinkScreen;
                // the link opens directly, as the menu's other links do.
                Event::AccessibilityHelp => {
                    super::packs::open_uri(super::options::ACCESSIBILITY_HELP_LINK)
                }
                Event::SwitchMod(index) => {
                    if let Some(dir) = Game::options_path().parent()
                        && let Some(on) = self.menu.options.switch_mod_saved(
                            &mut self.settings.mods,
                            index,
                            &horizon_client::logging::shared_dir(dir),
                        )
                        && self.settings.mods.switch_wasm_loaded(index).is_some()
                    {
                        let id = &self.settings.mods.installed[index].id;
                        mod_api::__private::set_mod_enabled(id, on);
                    }
                }
                #[cfg(feature = "switch-mods")]
                Event::NativeSettings(i) => {
                    if let Some(row) = self.settings.mods.installed.get_mut(i)
                        && let Some(page) = &mut row.native
                    {
                        page.settings = Game::native_page_settings(&row.id);
                    }
                }
                #[cfg(feature = "switch-mods")]
                Event::NativeSetting(i, j) => {
                    if let Some(row) = self.settings.mods.installed.get_mut(i)
                        && Game::persist_native_setting(row, j).is_none()
                        && let Some(page) = &mut row.native
                    {
                        page.settings = Game::native_page_settings(&row.id);
                    }
                }
                #[cfg(not(feature = "switch-mods"))]
                Event::NativeSettings(_) | Event::NativeSetting(..) => {}
                // The HUD editor needs a world: its button is inactive here.
                Event::HudEditor => {}
                // The startup menu runs before the game opens a control socket,
                // and before its sound engine (no clicks, no volume previews,
                // and no music tracks to list or play).
                Event::ButtonClick
                | Event::CopyAgentDetails
                | Event::ToggleRecording
                | Event::ExportRepro
                | Event::ListMusicTracks
                | Event::PlayMusicTrack(..)
                | Event::Volume(..) => {}
                Event::OpenStudioFolder => {
                    let dir = std::path::PathBuf::from("recordings");
                    let _ = std::fs::create_dir_all(&dir);
                    packs::open_folder(&dir);
                }
                Event::OpenStudioReplay(path) => {
                    self.menu.options_open = false;
                    self.menu.dragging = false;
                    self.menu.pending = Some(PendingWorldEntry::StudioReplay(path));
                }
            }
        }
    }

    /// `Game::narrator_hotkey` on the startup menu's screens.
    fn menu_narrator_hotkey(&mut self, event: &KeyEvent) {
        let letter = clipboard::shortcut_letter(&event.logical_key, event.physical_key);
        if letter != Some('b') {
            return;
        }
        let menu = &mut self.menu;
        let control_with_quirk = if cfg!(target_os = "macos") {
            menu.modifiers.super_key()
        } else {
            menu.modifiers.control_key()
        };
        let edit_box_focused = if menu.options_open {
            menu.options.typing()
        } else if menu.win.is_some() || menu.pending.is_some() {
            false
        } else {
            menu.title
                .as_mut()
                .is_some_and(|t| t.has_caret_field() || t.focused_field().is_some())
        };
        let hotkey = super::narrator::is_hotkey(
            event.state == ElementState::Pressed,
            control_with_quirk,
            letter,
            edit_box_focused,
            horizon_narrator::is_active(),
            self.settings.file.bool("narratorHotkey"),
        );
        if !hotkey {
            return;
        }
        let was_disabled = super::narrator::cycle_status(&mut self.settings);
        self.menu.options.layout_changed();
        super::narrator::update_status(
            self.settings.narrator(),
            &mut self.menu.pending_narrator_toast,
            Some,
        );
        self.save_menu_settings();
        self.menu
            .narration
            .status_changed(was_disabled, horizon_narrator::screen::Trigger::Keyboard);
    }

    fn menu_options_click(&mut self, drag: bool, right: bool) {
        let size = self.menu_size();
        let batch = HudBatch::new(size, self.settings.gui_scale_inputs());
        let Some(gui) = &self.gui else { return };
        self.menu.options.shift = self.menu.modifiers.shift_key();
        let events = self.menu.options.click(
            &mut self.settings,
            &gui.atlas,
            self.menu.cursor.0,
            self.menu.cursor.1,
            (batch.width, batch.height),
            [size[0] as i32, size[1] as i32],
            drag,
            right,
        );
        self.menu_option_events(events);
    }

    /// The Realms screen's join, once its address came back: queued like a click on a server.
    pub(super) fn poll_menu_realms(&mut self, event_loop: &dyn EventLoopCtl) {
        if let Some(action) = self
            .menu
            .title
            .as_mut()
            .and_then(Title::take_connect_request)
        {
            self.menu_action(event_loop, action);
        }
    }

    fn menu_action(&mut self, event_loop: &dyn EventLoopCtl, action: Action) {
        match action {
            Action::Quit => event_loop.exit(),
            Action::Options => self.open_menu_options(Page::Main),
            Action::Accessibility => self.open_menu_options(Page::Accessibility),
            Action::Language => self.open_menu_options(Page::Language),
            Action::Sounds => self.open_menu_options(Page::Sound),
            Action::Credits => self.open_menu_options(Page::Credits),
            Action::Mods => self.open_menu_options(Page::Mods),
            Action::OpenUri(uri) => super::packs::open_uri(&uri),
            Action::CopyText(text) => {
                use horizon_client::clipboard::Clipboard;
                self.menu.clipboard.set(&text);
            }
            Action::DataPacks { dir, selected } => {
                let resources = self.vanilla_root.clone();
                let additional = self.options.as_ref().map_or_else(Vec::new, |options| {
                    super::pack_finders::discover(mod_api::PackType::ServerData, &options.mods)
                        .into_iter()
                        .filter_map(|pack| pack.selection)
                        .collect()
                });
                self.menu
                    .options
                    .open_data_packs(dir, selected, resources, additional);
                self.menu.options_open = true;
            }
            action => {
                let name = self
                    .options
                    .as_ref()
                    .map_or_else(|| "Player".into(), |o| o.player_name());
                self.menu.queue_entry(action, name);
            }
        }
        self.save_menu_address();
    }

    /// The real mouse before the screen takes it: a move, a press or a
    /// scroll hands the pointer back from the keyboard (a press or a scroll
    /// where the mouse left it), and a left press focuses what it lands on.
    fn menu_key_focus_mouse(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::CursorMoved { .. } => {
                self.menu.key_focus_release();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.menu.key_focus_release() {
                    self.update_menu_cursor();
                }
                if *state == ElementState::Pressed && *button == MouseButton::Left {
                    let (cx, cy) = self.menu.cursor;
                    self.menu.key_origin = self
                        .menu_key_targets()
                        .into_iter()
                        .find(|t| {
                            let [x, y, w, h] = t.rect;
                            cx >= x && cy >= y && cx < x + w && cy < y + h
                        })
                        .map(|t| t.rect);
                }
            }
            WindowEvent::MouseWheel { .. } if self.menu.key_focus_release() => {
                self.update_menu_cursor();
            }
            _ => {}
        }
    }

    /// What the keyboard can focus on the screen last drawn.
    fn menu_key_targets(&self) -> Vec<Target> {
        let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
        key_focus::keyboard_targets(
            key_focus::on_screen(key_focus::drawn_targets(), (batch.width, batch.height)),
            false,
        )
    }

    /// `Screen.keyPressed`'s focus navigation on the title shown while
    /// resources load, as `Game::key_focus_key` does it in the game (the
    /// pointer sits on the focus; a step past a list's visible rows doesn't
    /// scroll it here). Whether the key was used.
    fn menu_key_focus(&mut self, event_loop: &dyn EventLoopCtl, key: KeyCode) -> bool {
        // This safety prompt owns its default and spatial navigation in Title.
        if !self.menu.options_open
            && self
                .menu
                .title
                .as_ref()
                .is_some_and(|t| matches!(t.mode, horizon_client::title::Mode::MissingMods { .. }))
        {
            return false;
        }
        let Some(nav) = key_focus::nav_of(key, self.menu.modifiers.shift_key()) else {
            return false;
        };
        let options = &self.menu.options;
        if self.gui.is_none()
            || self.menu.pending.is_some()
            || self.menu.win.is_some()
            || (self.menu.options_open
                && (options.selected_key.is_some() || options.selected_pad_action.is_some()))
        {
            return false;
        }
        let targets = self.menu_key_targets();
        if targets.is_empty() {
            return false;
        }
        let find = |rect: [f32; 4]| {
            targets
                .iter()
                .find(|t| t.rect.iter().zip(rect).all(|(a, b)| (a - b).abs() < 0.5))
                .copied()
        };
        let mut slider_edit = self.menu.key_slider_edit;
        let mut focus = self.menu.key_focus.and_then(|f| find(f.rect));
        if focus.is_none()
            && let Some(clicked) = self.menu.key_origin.and_then(find)
        {
            focus = Some(clicked);
            slider_edit = true;
        }
        let (typing, rows_take_enter) = if self.menu.options_open {
            (self.menu.options.typing(), false)
        } else if let Some(title) = &mut self.menu.title {
            (
                title.has_caret_field() || title.focused_field().is_some(),
                title.list_focused(),
            )
        } else {
            (false, false)
        };
        let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
        let ctx = key_focus::Context {
            slider_edit,
            typing,
            rows_take_enter,
            gui: (batch.width, batch.height),
        };
        let act = key_focus::act(nav, focus, &targets, ctx);
        if act == Act::Pass {
            return false;
        }
        if self.menu.key_focus.is_none() {
            self.menu.key_screen = self.menu.key_screen();
        }
        self.menu.key_origin = None;
        self.menu.key_focus = focus;
        self.menu.key_slider_edit = slider_edit;
        match (act, focus) {
            (Act::Focus(i), _) => {
                self.menu_key_focus_on(event_loop, targets[i]);
                self.menu.key_slider_edit = key_focus::slider_edit_on_focus(nav);
            }
            (Act::Step(button), Some(focus)) => {
                let rects: Vec<[f32; 4]> = targets.iter().map(|t| t.rect).collect();
                if let Some(i) =
                    horizon_client::gamepad::focus_step_rect(focus.rect, button, &rects)
                {
                    self.menu_key_focus_on(event_loop, targets[i]);
                }
            }
            (Act::Press, Some(focus)) => self.menu_key_click(event_loop, focus.center()),
            (Act::ToggleSlider, _) => self.menu.key_slider_edit = !slider_edit,
            (
                Act::Nudge(sign),
                Some(
                    focus @ Target {
                        kind: Kind::Slider { value, track },
                        ..
                    },
                ),
            ) => {
                let from = match self.menu.key_nudge {
                    Some((rect, x)) if rect == focus.rect => x,
                    _ => horizon_client::gamepad::slider_x(track, value),
                };
                let x = (from + sign).clamp(track[0], track[0] + track[1]);
                self.menu.key_nudge = Some((focus.rect, x));
                self.menu_key_click(event_loop, (x, focus.center().1));
            }
            _ => {}
        }
        if let Some(Target {
            kind: Kind::Slider { .. },
            ..
        }) = self.menu.key_focus
        {
            use horizon_client::screen_narrator::InputType;
            self.menu.narration.set_input(if self.menu.key_slider_edit {
                InputType::KeyboardTab
            } else {
                InputType::KeyboardArrow
            });
        }
        true
    }

    /// The keyboard's focus lands on `target`, the pointer with it (see
    /// `Game::key_focus_landed`).
    fn menu_key_focus_on(&mut self, event_loop: &dyn EventLoopCtl, target: Target) {
        let left = self.menu.key_focus.replace(target);
        self.menu.key_nudge = None;
        self.menu.key_slider_edit = false;
        self.menu.cursor = target.center();
        if left.is_some_and(|l| l.rect == target.rect) {
            return;
        }
        if left.is_some_and(|l| l.kind == Kind::Field)
            && target.kind != Kind::Field
            && !self.menu.options_open
            && let Some(title) = &mut self.menu.title
        {
            title.blur_field();
        }
        match target.kind {
            Kind::Field => self.menu_key_click(event_loop, key_focus::field_click(target.rect)),
            Kind::Row if !self.menu.options_open => {
                let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
                if let Some(title) = &mut self.menu.title {
                    title.focus_world_row(target.center(), (batch.width, batch.height));
                }
            }
            _ => {}
        }
    }

    /// A left click at `at` (GUI pixels), the pointer staying there.
    fn menu_key_click(&mut self, event_loop: &dyn EventLoopCtl, at: (f32, f32)) {
        self.menu.cursor = at;
        let was = std::mem::replace(&mut self.menu.key_synthetic, true);
        for state in [ElementState::Pressed, ElementState::Released] {
            let click = WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state,
                button: MouseButton::Left,
            };
            if let Err(e) = self.menu_event(event_loop, click) {
                log::warn!("Horizon: keyboard focus click: {e}");
            }
        }
        self.menu.key_synthetic = was;
    }

    pub(super) fn menu_event(
        &mut self,
        event_loop: &dyn EventLoopCtl,
        event: WindowEvent,
    ) -> Result<()> {
        if let WindowEvent::KeyboardInput { event, .. } = &event
            && let PhysicalKey::Code(key) = event.physical_key
        {
            if event.state == ElementState::Pressed {
                self.menu.physical_keys.insert(key);
            } else {
                self.menu.physical_keys.remove(&key);
            }
        }
        if let WindowEvent::KeyboardInput { event, .. } = &event {
            self.menu_narrator_hotkey(event);
        }
        // The real mouse takes the pointer back from the keyboard's focus.
        let synthetic = self.menu.key_synthetic;
        if !synthetic {
            self.menu_key_focus_mouse(&event);
        }
        // Fullscreen (F11) is the window's: not the screen's input; the
        // keyboard's own clicks aren't the mouse.
        let f11 = matches!(&event, WindowEvent::KeyboardInput { event, .. }
            if event.physical_key == PhysicalKey::Code(KeyCode::F11));
        if !f11 && !synthetic {
            super::narrator::narrate_input(&mut self.menu.narration, &event, self.menu.cursor);
        }
        // Screen.keyPressed: Tab, the arrows and Enter move and press the
        // focus, unless the focused widget or the screen keeps them.
        if let WindowEvent::KeyboardInput {
            event: key_event, ..
        } = &event
            && key_event.state == ElementState::Pressed
            && let PhysicalKey::Code(key) = key_event.physical_key
            && self.menu_key_focus(event_loop, key)
        {
            return Ok(());
        }
        match event {
            WindowEvent::CloseRequested => {
                if !self.settings.quit_shortcuts
                    && horizon_client::input::is_quit_shortcut_down(
                        self.menu.modifiers,
                        &self.menu.physical_keys,
                    )
                {
                    return Ok(());
                }
                self.save_menu_settings();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(size.width, size.height);
                }
                self.apply_menu_settings();
            }
            WindowEvent::RedrawRequested => {
                self.draw();
            }
            WindowEvent::ModifiersChanged(modifiers) => self.menu.modifiers = modifiers.state(),
            // `PackSelectionScreen.onFilesDrop`: a pack dropped on the window
            // joins the Create New World screen's data packs.
            WindowEvent::DroppedFile(path) => {
                let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
                let handled = self.menu.options_open
                    && self.gui.as_ref().is_some_and(|gui| {
                        self.menu.options.drop_resource_pack(
                            path.clone(),
                            &gui.atlas,
                            (batch.width, batch.height),
                        )
                    });
                if !handled && let Some(title) = &mut self.menu.title {
                    title.drop_file(path);
                }
            }
            WindowEvent::Focused(false) => {
                self.menu.modifiers = ModifiersState::empty();
                self.menu.physical_keys.clear();
                self.menu.dragging = false;
                if let Some(title) = &mut self.menu.title {
                    title.release();
                    title.release_field();
                }
                let events = self.menu.options.release();
                self.menu_option_events(events);
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && self.menu.pending.is_some() =>
            {
                if event.physical_key == PhysicalKey::Code(KeyCode::Escape) {
                    self.menu.pending = None;
                }
            }
            _ if self.gui.is_none() || self.menu.pending.is_some() => {}
            WindowEvent::KeyboardInput { event, .. } if self.menu.win.is_some() => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    let pressed = event.state == ElementState::Pressed;
                    if code == KeyCode::Escape && pressed {
                        self.menu.win = None;
                    } else if let Some(key) = horizon_client::win_screen::Key::from_code(code)
                        && let Some((win, _)) = &mut self.menu.win
                    {
                        win.key(key, pressed);
                    }
                }
            }
            WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. }
                if self.menu.win.is_some() => {}
            WindowEvent::CursorMoved { position, .. } => {
                self.menu.pointer = (position.x, position.y);
                self.update_menu_cursor();
                if self.menu.options_open && self.menu.dragging {
                    self.menu_options_click(true, false);
                } else if let Some(title) = &mut self.menu.title {
                    let size = self
                        .renderer
                        .as_ref()
                        .map_or([1280, 720], |r| [r.config.width, r.config.height]);
                    let b = HudBatch::new(size, self.settings.gui_scale_inputs());
                    title.drag(self.menu.cursor, (b.width, b.height));
                    title.drag_field(&self.gui.as_ref().unwrap().atlas, self.menu.cursor.0);
                }
            }
            WindowEvent::MouseInput { state, button, .. } if self.menu.options_open => {
                if state == ElementState::Pressed && self.menu.options.selected_key.is_some() {
                    self.menu.options.modifiers = glfw_modifiers(self.menu.modifiers);
                    let events = self.menu.options.bind_mouse(&mut self.settings, button);
                    self.menu_option_events(events);
                } else if matches!(button, MouseButton::Left | MouseButton::Right) {
                    if state == ElementState::Pressed {
                        self.menu.dragging = button == MouseButton::Left;
                        self.menu_options_click(false, button == MouseButton::Right);
                    } else if button == MouseButton::Left {
                        self.menu.dragging = false;
                        let events = self.menu.options.release();
                        self.menu_option_events(events);
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
                if let (Some(title), Some(gui)) = (&mut self.menu.title, &self.gui) {
                    if state == ElementState::Released {
                        title.release();
                        title.release_field();
                    } else {
                        let (action, _) = title.click(
                            self.menu.cursor.0,
                            self.menu.cursor.1,
                            (batch.width, batch.height),
                        );
                        title.press_field(
                            &gui.atlas,
                            self.menu.cursor,
                            (batch.width, batch.height),
                            self.menu.modifiers.shift_key(),
                        );
                        title.press_rules(
                            &gui.atlas,
                            self.menu.cursor,
                            (batch.width, batch.height),
                        );
                        self.menu_action(event_loop, action);
                    }
                }
            }
            // AbstractSelectionList.mouseClicked: a world row takes a click
            // of any button, so the middle one selects it without joining.
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Middle,
                ..
            } => {
                let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
                if let Some(title) = &mut self.menu.title {
                    title.select_world_at(
                        self.menu.cursor.0,
                        self.menu.cursor.1,
                        (batch.width, batch.height),
                    );
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let raw = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 30.0) as f32,
                };
                let amount = if self.settings.discrete_scroll {
                    horizon_client::mouse::java_signum(f64::from(raw)) as f32
                } else {
                    raw
                } * self.settings.mouse_wheel_sensitivity;
                let size = self.menu_size();
                let batch = HudBatch::new(size, self.settings.gui_scale_inputs());
                if self.menu.options_open {
                    let events = self.menu.options.wheel(
                        &mut self.settings,
                        (batch.width, batch.height),
                        self.menu.cursor,
                        [size[0] as i32, size[1] as i32],
                        amount,
                    );
                    self.menu_option_events(events);
                } else if let Some(title) = &mut self.menu.title {
                    title.scroll_worlds(amount, self.menu.cursor, (batch.width, batch.height));
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Released && self.menu.options_open =>
            {
                if let PhysicalKey::Code(key) = event.physical_key {
                    self.menu.options.modifiers = glfw_modifiers(self.menu.modifiers);
                    let events = self.menu.options.key_released(&mut self.settings, key);
                    self.menu_option_events(events);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if event.physical_key == PhysicalKey::Code(KeyCode::F11) {
                    self.settings.fullscreen = !self.settings.fullscreen;
                    self.apply_menu_settings();
                    self.save_menu_settings();
                } else if self.menu.options_open {
                    let shortcut = self.menu.shortcut(&event);
                    let atlas = &self.gui.as_ref().unwrap().atlas;
                    let handled = shortcut.is_some_and(|s| {
                        self.menu
                            .options
                            .shortcut(atlas, s, &mut self.menu.clipboard)
                    });
                    if !handled && let PhysicalKey::Code(key) = event.physical_key {
                        self.menu.options.modifiers = glfw_modifiers(self.menu.modifiers);
                        let events = self.menu.options.key(
                            &mut self.settings,
                            atlas,
                            key,
                            event.text.as_deref(),
                        );
                        self.menu_option_events(events);
                    }
                } else {
                    let batch = HudBatch::new(self.menu_size(), self.settings.gui_scale_inputs());
                    let action = self.menu.title_key(&event, (batch.width, batch.height));
                    self.menu_action(event_loop, action);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn draw_menu(&mut self, batch: &mut HudBatch) {
        let Some(gui) = &self.gui else {
            // The pack's screens do not exist yet: the boot screen holds the
            // window, the wordmark and the console's lines while they load.
            // The Switch shows no console: at 720p its log lines (some several
            // rows long) climb into the wordmark, and laying them out again
            // every frame takes the main thread from the loaders.
            let logs = if cfg!(target_os = "horizon") {
                Vec::new()
            } else {
                horizon_client::logging::recent_lines()
            };
            horizon_client::ui_theme::draw_boot(&self.boot, batch, &logs);
            return;
        };
        // `Gui.setScreen` clears the focus of the screen it leaves
        // (`Screen.clearFocus`): the title behind the options, and the one
        // that comes back, start with no button highlighted.
        let screen = self.menu.key_screen();
        if super::pad_menu::another_screen_is_front(&mut self.menu.focus_screen, screen) {
            self.menu.options.clear_click_focus();
            if let Some(title) = self.menu.title.as_mut()
                && !matches!(title.mode, horizon_client::title::Mode::MissingMods { .. })
            {
                title.focused_button = None;
            }
        }
        if cfg!(target_os = "horizon")
            && matches!(&self.menu.pending, Some(PendingWorldEntry::Local { .. }))
        {
            let progress = match &self.loaded {
                Some(Ok(loaded)) => loaded
                    .rest_loader
                    .as_ref()
                    .map_or(1.0, |loader| loader.progress.fraction()),
                _ => self.progress.fraction(),
            };
            widgets::begin_screen(|| screen_info::level_loading(Some(progress), &screen_info::tr));
            horizon_client::level_loading::draw_local_world(
                batch,
                &gui.atlas,
                "horizon.loading.resources",
                Some(progress),
            );
        } else if self.menu.pending.is_some() {
            #[cfg(target_os = "horizon")]
            horizon_client::level_loading::draw_progress(
                batch,
                &gui.atlas,
                self.progress.line(),
                self.progress.fraction(),
            );
            #[cfg(not(target_os = "horizon"))]
            horizon_client::level_loading::draw_loading_overlay(
                batch,
                &gui.atlas,
                self.progress.line(),
                self.progress.fraction(),
                self.settings.file.bool("darkMojangStudiosBackground"),
            );
            let (bars, lines) = super::startup_progress::shown();
            horizon_client::level_loading::draw_mod_progress(batch, &gui.atlas, &bars, &lines);
        } else if let Some((win, frame)) = &mut self.menu.win {
            let now = Instant::now();
            // 20 ticks a second: the startup menu runs no tick rate.
            let delta_ticks = now.duration_since(*frame).as_secs_f32() * 20.0;
            *frame = now;
            horizon_client::widgets::begin_screen(|| win.screen_info());
            win.draw_background(batch, &gui.atlas, Default::default());
            win.draw_contents(batch, &gui.atlas, delta_ticks);
            if win.finished(batch.height) {
                self.menu.win = None;
            }
        } else if self.menu.options_open {
            let pack = (self.renderer.as_ref()).and_then(|r| r.native_pack_name());
            if self.settings.running_pack.as_deref() != pack {
                self.settings.running_pack = pack.map(str::to_owned);
            }
            let output = self
                .renderer
                .as_ref()
                .map_or(Default::default(), |r| r.output());
            self.menu
                .options
                .draw_background(&self.settings, output, batch, &gui.atlas);
            self.menu
                .options
                .draw_contents(&self.settings, batch, &gui.atlas, self.menu.cursor);
            self.menu
                .options
                .draw_overlays(batch, &gui.atlas, self.menu.cursor);
        } else if let Some(title) = &mut self.menu.title {
            title.poll_backup();
            if std::mem::take(&mut title.onboarding_finished) {
                // Options.onboardingAccessibilityFinished.
                self.settings.file.set(
                    "onboardAccessibility",
                    horizon_client::options_file::V::Bool(false),
                );
                self.settings.save(&Game::options_path());
            }
            for found in title.lan_found_narrations((batch.width, batch.height)) {
                horizon_narrator::say_system_queued(&found.plain());
            }
            let items = match &self.loaded {
                Some(Ok(loaded)) => Some(&*loaded.pack.item_renderer),
                _ => None,
            };
            title.draw_with_items(
                &gui.atlas,
                items,
                batch,
                self.menu.cursor,
                self.settings.file.bool("hideSplashTexts"),
                self.settings.file.bool("hideServerAddress"),
                &mut |_, _| {},
            );
        }
        if self.menu.pending.is_none()
            && self.menu.win.is_none()
            && self.menu.nav.pos.is_some()
            && let Some(focus) = self.menu.nav.focus
        {
            key_focus::draw_outline(&gui.atlas, batch, focus);
        }
        if let Some(focus) = self.menu.key_focus
            && self.menu.pending.is_none()
            && self.menu.win.is_none()
        {
            key_focus::draw_outline(&gui.atlas, batch, focus);
        }
        #[cfg(target_os = "horizon")]
        if self.menu.pending.is_none() && let Some(keyboard) = &self.menu.pads.menu.osk {
            let top = self.menu.nav.focus.is_some_and(|f| f.center().1 > batch.height / 2.0);
            let glyphs = horizon_client::pad_glyph::Glyphs::of(
                &self.settings.controller,
                self.menu.pads.style,
            );
            let mut ui = horizon_client::ui_theme::Ui::new(&gui.atlas, batch, self.menu.cursor);
            keyboard.draw(&mut ui, top, glyphs);
            ui.finish();
        }
        // No ClientHost exists while resources load. Toast candidates are
        // admitted on handoff to Game, before their first animation or sound.
    }

    pub(super) fn restart_menu_resources(&mut self) -> Result<()> {
        if !self.menu.reload_packs || self.loaded.is_none() {
            return Ok(());
        }
        if let Some(Ok(loaded)) = &mut self.loaded {
            if let Some(loader) = &loaded.rest_loader
                && !loader.ready()?
            {
                return Ok(());
            }
            if let Some(loader) = loaded.rest_loader.take()
                && let Err(error) = loader.finish()
            {
                log::warn!("Horizon: replaced resource generation failed: {error}");
            }
        }
        self.loaded = None;
        self.delivered = false;
        if let Some(handle) = self.handle.take() {
            handle.join().map_err(|payload| {
                format!("resource loader panicked: {}", panic_text(payload.as_ref()))
            })?;
        }
        self.progress = Progress::new();
        let options = self.options.as_ref().ok_or("loading already finished")?;
        let (receiver, handle) = spawn_loader(
            options,
            &self.settings,
            options.execution_role.into(),
            &self.vanilla_root,
            self.started,
            &self.progress,
        )?;
        self.receiver = receiver;
        self.handle = Some(handle);
        self.menu.reload_packs = false;
        Ok(())
    }
}

/// The Mods screen before a game exists lists the installed packages as `Game::start_mods`
/// does, without what loading finds out (refusals, the native mods built in). A file that
/// can't be read gets the same row as there, so it doesn't vanish from the list.
fn list_menu_mods(
    mods: &mut horizon_client::mod_list::ModList,
    selected: &[horizon_mod_package::selection::SelectedPackage],
) {
    use horizon_client::mod_list::{DIR, Installed, ModInfo};
    mods.installed.clear();
    mods.info.clear();
    let dir = Game::game_dir().join(DIR);
    let paths = horizon_mod_package::find(&dir);
    log::info!(
        "Horizon: Mods screen: {} package(s) in {}",
        paths.len(),
        dir.display()
    );
    for path in paths {
        let from_disk;
        let package = if let Some(found) = selected.iter().find(|found| found.path == path) {
            &found.package
        } else {
            from_disk = match horizon_mod_package::Package::read(&path) {
                Ok(package) => package,
                Err(e) => {
                    log::warn!("Horizon: Mods screen: can't read {}: {e}", path.display());
                    mods.installed.push(Installed {
                        id: String::new(),
                        title: path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        description: String::new(),
                        problem: Some(format!("Can't be read: {e}")),
                        dev: false,
                        native: None,
                    });
                    continue;
                }
            };
            &from_disk
        };
        let m = &package.manifest;
        let info = ModInfo::of(m, package.icon.as_ref());
        let problem = None;
        #[cfg(feature = "switch-mods")]
        let (info, problem) = if m.wasm.is_some() {
            let mut info = info;
            info.switch_wasm_loaded = Some(mod_api::__private::mod_index(&m.id).is_some());
            (
                info,
                crate::entry::code_refusal(&m.id).map(|why| format!("Not loaded: {why}")),
            )
        } else {
            (info, problem)
        };
        #[cfg(feature = "switch-mods")]
        let native = if info.switch_wasm_loaded == Some(true) {
            let settings = Game::native_page_settings(&m.id);
            (!settings.is_empty()).then_some(horizon_client::mod_list::NativePage {
                settings,
                ..Default::default()
            })
        } else {
            None
        };
        #[cfg(not(feature = "switch-mods"))]
        let native = None;
        mods.info.insert(m.id.clone(), info);
        mods.installed.push(Installed {
            id: m.id.clone(),
            title: format!("{} {}", m.name, m.version),
            description: m.description.clone(),
            problem,
            dev: false,
            native,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "switch-mods")]
    #[test]
    fn opening_mod_config_on_the_title_refreshes_registered_settings() {
        use horizon_client::mod_list::{Installed, NativePage, NativeSetting, NativeSettingValue};
        use mod_api::{Hooks, Registrar, RegistrationContext, SettingSpec};

        struct TestMod;
        #[mod_api::__subscriptions]
        impl Hooks for TestMod {
            fn register(&self, registrar: &mut dyn Registrar, _: &RegistrationContext) {
                registrar
                    .register_setting(SettingSpec::range(
                        "size", "test.size", 48.0, 200.0, 8.0, 48.0,
                    ))
                    .unwrap();
            }
        }

        let id = "test_title_mod_config";
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(id, Box::new(TestMod))].into();
        mod_platform::testing::with_mods(mods.clone(), || {
            mod_platform::__private::part_tests::install_parts_fixture(&mods).unwrap();
            let (_sender, receiver) = std::sync::mpsc::channel();
            let mut loading = loading(receiver);
            loading.settings.mods.installed.push(Installed {
                id: id.into(),
                title: id.into(),
                description: String::new(),
                problem: None,
                dev: false,
                native: Some(NativePage {
                    mappings: Vec::new(),
                    settings: vec![NativeSetting {
                        key: "size".into(),
                        label: "test.size".into(),
                        tooltip: None,
                        value: NativeSettingValue::Range {
                            min: 48.0,
                            max: 200.0,
                            step: 8.0,
                            value: 96.0,
                        },
                    }],
                }),
            });
            loading.menu_option_events(vec![Event::NativeSettings(0)]);
            let page = loading.settings.mods.installed[0].native.as_ref().unwrap();
            assert!(matches!(
                page.settings[0].value,
                NativeSettingValue::Range { value: 48.0, .. }
            ));
        });
    }

    #[test]
    fn the_title_catalog_is_available_when_mods_opens_from_settings() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut loading = loading(receiver);
        sender
            .send(LoaderMsg::ModCatalog(
                vec![horizon_client::mod_list::Installed {
                    id: "coords_hud".into(),
                    title: "Coordinates HUD".into(),
                    description: String::new(),
                    problem: None,
                    dev: false,
                    native: None,
                }],
                Default::default(),
            ))
            .unwrap();
        loading.poll_menu_resources().unwrap();
        loading.menu.options.open_at(false, Page::Main);
        loading.menu.options.show(Page::Mods);
        assert_eq!(loading.settings.mods.installed[0].id, "coords_hud");
    }

    #[test]
    fn a_server_joined_at_start_is_kept_in_the_server_list() {
        let root = std::env::temp_dir().join(format!("horizon-quick-play-{}", std::process::id()));
        let saves = root.join("saves");
        std::fs::create_dir_all(&saves).unwrap();
        let entry = quick_play_server(&saves, "play.example.org:25570", "Player".into());
        assert!(
            matches!(&entry, PendingWorldEntry::Server { address, .. } if address == "play.example.org:25570")
        );
        quick_play_server(&saves, "play.example.org:25570", "Player".into());
        let file = horizon_client::multiplayer::servers_file(&saves);
        let (shown, hidden) = horizon_protocol::servers::load_all(&file);
        let _ = std::fs::remove_dir_all(&root);
        // One hidden entry, which the pack prompt's answer is saved to.
        assert!(shown.is_empty());
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].ip, "play.example.org:25570");
        assert_eq!(hidden[0].accept_textures, None);
    }

    fn gui(root: &std::path::Path) -> UiResources {
        UiResources {
            atlas: HudAtlas::fonts(&horizon_assets::resource_source::ResourceSource::directory(
                root.to_path_buf(),
            ))
            .unwrap(),
            panorama: Arc::new(horizon_client::gfx::panorama::Faces::colour([
                96, 110, 111, 255,
            ])),
            splashes: Arc::from(""),
        }
    }

    fn loading(receiver: Receiver<LoaderMsg>) -> Loading {
        Loading {
            window: None,
            renderer: None,
            boot: horizon_client::hud::HudAtlas::boot(),
            gui: None,
            settings: Settings::default(),
            fullscreen: horizon_client::window::FullscreenState::new(false),
            video_modes: Default::default(),
            options: None,
            vanilla_root: PathBuf::new(),
            pack_error: None,
            started: Instant::now(),
            panorama_rotation: Default::default(),
            limiter: horizon_client::window::FramerateLimiter::new(0),
            frame_clock: Default::default(),
            progress: Progress::new(),
            receiver,
            loaded: None,
            delivered: false,
            handle: None,
            shown: false,
            ui_at: None,
            title_drawn: false,
            menu: StartupMenu::default(),
            error: None,
        }
    }

    #[test]
    fn dropping_loading_cancels_and_joins_the_unpublished_generation() {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let mut loading = loading(receiver);
        let progress = loading.progress.clone();
        let (cancelled, wait_cancelled) = std::sync::mpsc::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let (stopped, wait_stopped) = std::sync::mpsc::channel();
        loading.handle = Some(std::thread::spawn(move || {
            while progress.check().is_ok() {
                std::thread::yield_now();
            }
            cancelled.send(()).unwrap();
            wait_release.recv().unwrap();
            stopped.send(()).unwrap();
        }));
        // Loading owns platform window state and must be dropped on this thread. A helper
        // observes cancellation and releases the simulated read without a timing-based sleep.
        std::thread::scope(|scope| {
            scope.spawn(move || {
                wait_cancelled.recv_timeout(Duration::from_secs(5)).unwrap();
                release.send(()).unwrap();
            });
            drop(loading);
            wait_stopped.try_recv().unwrap();
        });
    }

    #[test]
    #[ignore = "daily"]
    fn queued_creation_is_reconciled_at_handoff() {
        use horizon_client::gamerules::Value;
        use mod_api::{Hooks, Registrar, RegistrationContext};
        struct Mod;
        #[mod_api::__subscriptions]
        impl Hooks for Mod {
            fn register(&self, registrar: &mut dyn Registrar, _: &RegistrationContext) {
                registrar.game_rule_category("machines").unwrap();
                registrar
                    .game_rule_bool("enabled", "example:machines", true)
                    .unwrap();
            }
        }
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new("example", Box::new(Mod))].into();
        mod_platform::testing::with_mods(mods, || {
            super::super::native_entity_refs::tests::with_client_game(|game| {
                let saves = std::env::temp_dir()
                    .join(format!("horizon-startup-rules-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&saves);
                let mut title = game.new_title(saves);
                title.enter_singleplayer();
                let Action::Create { mut options, .. } = title.create_action() else {
                    panic!("creation")
                };
                options.rules.set("keep_inventory", Value::Bool(true));
                let mut menu = StartupMenu {
                    title: Some(title),
                    pending: Some(PendingWorldEntry::Local {
                        folder: "test".into(),
                        name: None,
                        seed: Some(1),
                        creative: true,
                        create: Some(Box::new(options)),
                        existing_only: false,
                    }),
                    ..Default::default()
                };
                menu.handoff(game);
                let Some(PendingWorldEntry::Local {
                    create: Some(options),
                    ..
                }) = &game.pending_entry
                else {
                    panic!("pending")
                };
                assert_eq!(
                    options.rules.get("example:enabled"),
                    Some(Value::Bool(true))
                );
                assert_eq!(options.rules.get("keep_inventory"), Some(Value::Bool(true)));
                let request = super::super::world_loading::WorldRequest::new(
                    "test",
                    None,
                    None,
                    true,
                    Some(options),
                    options.rules.registry().clone(),
                )
                .unwrap();
                assert!(Arc::ptr_eq(
                    &request.rule_registry,
                    options.rules.registry()
                ));
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn live_gui_scale_uses_the_current_owner() {
        let (_, receiver) = std::sync::mpsc::channel();
        let mut first = loading(receiver);
        let (_, receiver) = std::sync::mpsc::channel();
        let mut second = loading(receiver);
        first.settings.gui_scale = 3;
        second.settings.gui_scale = 3;
        second.settings.force_unicode = true;
        let view = |owner: &Loading| {
            let batch = HudBatch::new([960, 720], owner.settings.gui_scale_inputs());
            (batch.scale, batch.width, batch.height)
        };
        assert_eq!(view(&first), (3.0, 320.0, 240.0));
        assert_eq!(view(&second), (4.0, 240.0, 180.0));
        super::super::native_entity_refs::tests::with_game(|server| {
            server.settings.gui_scale = 1;
            server.apply_ui_settings();
            assert_eq!(view(&first), (3.0, 320.0, 240.0));
            assert_eq!(view(&second), (4.0, 240.0, 180.0));
        });
        first.settings.force_unicode = true;
        first.menu.pointer = (400.0, 200.0);
        first.apply_menu_settings();
        assert_eq!(view(&first), (4.0, 240.0, 180.0));
        assert_eq!(first.menu.cursor, (100.0, 50.0));
    }

    #[test]
    #[ignore = "daily"]
    fn resource_pack_drops_import_from_startup_and_game_options() {
        if super::super::native_entity_refs::tests::run_fresh_cases(
            "game::startup_menu::tests::resource_pack_drops_import_from_startup_and_game_options",
            "HORIZON_RESOURCE_PACK_DROP_CHILD",
            &["import"],
        ) {
            return;
        }
        // Only this exact test runs in the child. Keep the game directory empty,
        // separate from the isolated homes created by run_fresh_cases.
        let previous_dir = std::env::current_dir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        std::env::set_current_dir(scratch.path()).unwrap();
        struct Loop;
        impl EventLoopCtl for Loop {
            fn exit(&self) {}
            fn set_control_flow(&self, _: winit::event_loop::ControlFlow) {}
        }
        let root =
            PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").expect("prepared resources"));
        let game_dir = std::env::current_dir().unwrap();
        assert!(
            std::fs::read_dir(&game_dir).unwrap().next().is_none(),
            "run the built test executable directly from an empty scratch game directory"
        );
        let source = game_dir.join("drop-fixtures");
        std::fs::create_dir(&source).unwrap();
        for name in ["Startup pack", "Game pack"] {
            let path = source.join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("pack.mcmeta"),
                br#"{"pack":{"pack_format":1,"description":"Drop test"}}"#,
            )
            .unwrap();
        }
        let (_sender, receiver) = std::sync::mpsc::channel();
        let mut loading = loading(receiver);
        loading.gui = Some(gui(&root));
        loading.vanilla_root = root.clone();
        loading.open_menu_options(Page::Packs);
        loading
            .menu_event(&Loop, WindowEvent::DroppedFile(source.join("Startup pack")))
            .unwrap();
        assert!(
            loading
                .menu
                .options
                .pack_screen
                .as_ref()
                .unwrap()
                .confirming()
        );
        assert!(!packs::packs_dir().join("Startup pack").exists());
        let batch = HudBatch::new(loading.menu_size(), loading.settings.gui_scale_inputs());
        let events = loading.menu.options.click(
            &mut loading.settings,
            &loading.gui.as_ref().unwrap().atlas,
            batch.width / 2.0 - 150.0,
            batch.height / 2.0 + 20.0,
            (batch.width, batch.height),
            [1280, 720],
            false,
            false,
        );
        assert!(events.iter().any(|e| matches!(e, Event::ImportPacks(_))));
        loading.menu_option_events(events);
        assert!(
            packs::packs_dir()
                .join("Startup pack/pack.mcmeta")
                .is_file()
        );
        assert!(
            loading
                .menu
                .options
                .pack_infos
                .iter()
                .any(|p| p.id == "file/Startup pack")
        );
        assert!(loading.settings.resource_packs.is_empty());

        super::super::native_entity_refs::tests::with_client_game(|game| {
            game.title = Some(game.new_title(PathBuf::from("saves")));
            game.open_options_at(true, Page::Packs);
            game.handle_window_event_inner(
                &Loop,
                WindowEvent::DroppedFile(source.join("Game pack")),
            );
            assert!(game.ui.options.pack_screen.as_ref().unwrap().confirming());
            assert!(!packs::packs_dir().join("Game pack").exists());
            let size = game.gui_size();
            let events = game.ui.options.click(
                &mut game.settings,
                &game.gui.atlas,
                size.0 / 2.0 - 150.0,
                size.1 / 2.0 + 20.0,
                size,
                [1280, 720],
                false,
                false,
            );
            assert!(events.iter().any(|e| matches!(e, Event::ImportPacks(_))));
            game.handle_option_events(events).unwrap();
            assert!(packs::packs_dir().join("Game pack/pack.mcmeta").is_file());
            assert!(
                game.ui
                    .options
                    .pack_infos
                    .iter()
                    .any(|p| p.id == "file/Game pack")
            );
            assert!(game.settings.resource_packs.is_empty());
        });
        std::env::set_current_dir(previous_dir).unwrap();
    }

    #[test]
    fn the_world_renderer_waits_for_the_first_title_frame() {
        let (_send, receiver) = std::sync::mpsc::channel();
        let mut loading = loading(receiver);
        // No menu bundle yet: nothing to wait for.
        assert!(loading.ready_for_handoff());
        // The title artwork is up but no frame of it was presented.
        loading.ui_at = Some(Instant::now());
        assert!(!loading.ready_for_handoff());
        loading.title_drawn = true;
        assert!(loading.ready_for_handoff());
        // A window never asked to redraw doesn't hold the start for long.
        loading.title_drawn = false;
        loading.ui_at = Instant::now().checked_sub(Duration::from_secs(2));
        assert!(loading.ready_for_handoff());
    }

    #[test]
    fn menu_is_usable_while_the_core_worker_is_blocked() {
        let root = std::env::temp_dir().join("horizon-startup-menu-no-world-resources");
        let (sender, receiver) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (published, published_rx) = std::sync::mpsc::channel();
        let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            sender
                .send(LoaderMsg::Ui(gui(&worker_root), worker_root))
                .unwrap();
            published.send(()).unwrap();
            wait.recv().unwrap();
            sender
                .send(LoaderMsg::Done(Err("core failure".into())))
                .unwrap();
        });
        published_rx.recv().unwrap();
        let mut loading = loading(receiver);
        loading.poll_menu_resources().unwrap();
        assert!(loading.gui.is_some());
        assert!(loading.loaded.is_none());
        assert!(!worker.is_finished());
        // Navigate and enter a world name without a registry, biomes, pack
        // tables or a Game. Replacing fallback artwork preserves this state.
        let title = loading.menu.title.as_mut().unwrap();
        title.mode = horizon_client::title::Mode::Create {
            name: String::new(),
            seed: "42".into(),
            creative: true,
            focus: 0,
            options: Default::default(),
        };
        title.type_text("My world");
        loading.set_ui(gui(&root), root);
        let action = loading.menu.title.as_ref().unwrap().create_action();
        loading.menu.queue_entry(action, "Player".into());
        assert!(
            matches!(&loading.menu.pending, Some(PendingWorldEntry::Local {
            name: Some(name), seed: Some(42), creative: true, create: Some(_), ..
        }) if name == "My world")
        );
        let mut batch = HudBatch::scratch([1280, 720]);
        loading.draw_menu(&mut batch);
        assert!(
            !batch.vertices.is_empty(),
            "queued entry draws loading progress"
        );
        release.send(()).unwrap();
        worker.join().unwrap();
        loading.poll_menu_resources().unwrap();
        assert!(matches!(loading.loaded, Some(Err(ref error)) if error == "core failure"));
    }

    #[test]
    fn queued_server_keeps_address_player_identity_and_lan_kind() {
        let mut menu = StartupMenu::default();
        menu.queue_entry(
            Action::Connect {
                address: "localhost:25565".into(),
                lan: true,
                realm: false,
            },
            "Guest".into(),
        );
        assert!(
            matches!(menu.pending.take(), Some(PendingWorldEntry::Server { address, name, lan: true, .. })
            if address == "localhost:25565" && name == "Guest")
        );
        assert!(menu.pending.take().is_none(), "an entry is consumed once");
    }

    #[test]
    fn create_new_world_from_the_world_list_hands_the_title_to_the_game() {
        // horizon-nx#12 and #13: on the Switch the menu keeps the title until something needs the
        // game (`Loading::can_finish`). Create New World over a world list asks for the world
        // generation data first, which only the game reads; a menu that waited for a world entry
        // stayed on "Preparing for world creation..." until a world had been played.
        let root = std::env::temp_dir().join(format!(
            "horizon-startup-create-from-list-{}",
            std::process::id()
        ));
        let mut title = Title::new(root.join("saves"), &root, "");
        title.mode = horizon_client::title::Mode::Select {
            worlds: Vec::new(),
            selected: None,
        };
        let mut menu = StartupMenu {
            title: Some(title),
            ..Default::default()
        };
        assert!(!menu.needs_game(), "browsing the title stays in the menu");
        let title = menu.title.as_mut().unwrap();
        title.focused_button = Some(11);
        assert_eq!(title.confirm_key_size((480.0, 262.0)), (Action::None, true));
        assert!(title.preparing());
        assert!(menu.needs_game(), "the game reads the world generation data");
        // The game's read ends with the create screen (`Game::poll_world_creation`).
        menu.title.as_mut().unwrap().finish_preparing();
        assert!(matches!(
            menu.title.as_ref().unwrap().mode,
            horizon_client::title::Mode::Create { .. }
        ));
        assert!(!menu.needs_game());
    }

    #[test]
    fn a_failed_generation_keeps_its_error_after_the_loader_ends() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            sender
                .send(LoaderMsg::Done(Err("missing facts.json".into())))
                .unwrap();
        });
        let mut loading = loading(receiver);
        loading.handle = Some(worker);
        while loading.loaded.is_none() {
            loading.poll_menu_resources().unwrap();
        }
        // App::about_to_wait takes the result to report it; the loop may poll
        // once more before it exits, with the loader gone.
        assert!(matches!(loading.loaded.take(), Some(Err(e)) if e == "missing facts.json"));
        while !loading.handle.as_ref().is_none_or(JoinHandle::is_finished) {
            std::thread::yield_now();
        }
        loading.poll_menu_resources().unwrap();
        assert!(loading.loaded.is_none());
    }

    #[test]
    fn a_panicking_loader_reports_its_panic() {
        let (sender, receiver) = std::sync::mpsc::channel::<LoaderMsg>();
        let worker = std::thread::spawn(move || {
            let _sender = sender;
            panic!("atlas has no fonts");
        });
        while !worker.is_finished() {
            std::thread::yield_now();
        }
        let mut loading = loading(receiver);
        loading.handle = Some(worker);
        assert_eq!(
            loading.poll_menu_resources().unwrap_err().to_string(),
            "resource loader stopped before finishing: atlas has no fonts"
        );
    }

    #[test]
    fn disconnected_core_worker_is_reported_instead_of_waiting_forever() {
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(sender);
        let mut loading = loading(receiver);
        assert_eq!(
            loading.poll_menu_resources().unwrap_err().to_string(),
            "resource loader stopped before finishing: no loader thread was running"
        );
    }
}
