//! Horizon's Coordinates HUD, formerly the WebAssembly SDK's example mod: the block position and
//! the direction the player faces in a box in the top-left corner, `/where` to put the position in
//! chat and `/coords` to hide or show the box, drawn and written as 2.0.0 did, and giving way to
//! F3's debug screen as 2.0.0 did. Its setting keeps the file of earlier versions
//! (`horizon-mods/.horizon-mod-data/coords_hud/shown`).
use mod_api::{
    ClientHost, Command, CommandEvent, Corner, Flow, Hooks, RegisterClientCommandsEvent, Registrar,
    RegistrationContext, RenderGuiPostEvent, SettingSpec, Text,
};

/// The mod's id: its settings folder.
pub const ID: &str = "coords_hud";
pub const BUILT: mod_api::__private::native::BuiltMod = mod_api::__private::native::BuiltMod {
    id: ID,
    version: env!("CARGO_PKG_VERSION"),
    side: mod_api::Side::Client,
};
pub const MANIFEST: &str = include_str!("../horizon-mod.toml");
pub const ICON: &[u8] = include_bytes!("../icon.png");
pub const ASSETS: &[(&str, &[u8])] = &[(
    "assets/coords_hud/lang/en_us.json",
    include_bytes!("../assets/coords_hud/lang/en_us.json"),
)];
/// The WebAssembly mods' panel: translucent black, white text with a shadow.
pub const BACKGROUND: u32 = 0x7800_0000;
/// Opaque white (2.0.0's `0xFFFFFF`, in `argb` as the SDK takes it).
pub const INK: u32 = 0xFFFF_FFFF;
/// A line's height and the text's inset, in GUI pixels.
pub const LINE: f32 = 10.0;
pub const PADDING: f32 = 2.0;
/// The corner the box shows in, as 2.0.0's.
pub const CORNER: Corner = Corner::TopLeft;
#[derive(Clone, Copy)]
enum Action {
    Toggle,
    Where,
}

pub const TOGGLE_ID: &str = "coords_hud.toggle";
pub const WHERE_ID: &str = "coords_hud.where";

const COMMANDS: [(&str, Action); 2] = [("where", Action::Where), ("coords", Action::Toggle)];

/// The statically linked entry uses the same hooks as a runtime-loaded native mod.
pub fn entry() -> mod_api::ModEntry {
    mod_api::ModEntry::new(ID, Box::new(CoordsHud))
}

/// The setting the player picks on Coordinates HUD's page in Options > Mods: the box shown or
/// hidden, kept in `shown` (`true`/`false`) as earlier versions kept it.
pub fn settings() -> [SettingSpec; 1] {
    [
        SettingSpec::toggle("shown", "coords_hud.setting.shown", true)
            .tooltip("coords_hud.setting.shown.tooltip"),
    ]
}

/// Direction.fromYRot: yaw 0 faces south, 90 west.
pub fn facing(yaw: f32) -> &'static str {
    let i = (yaw / 90.0 + 0.5).floor() as i32 & 3;
    [
        "coords_hud.direction.south",
        "coords_hud.direction.west",
        "coords_hud.direction.north",
        "coords_hud.direction.east",
    ][i as usize]
}

fn lines(translate: impl Fn(&str) -> String, [x, y, z]: [f64; 3], yaw: f32) -> [String; 2] {
    [
        translate("coords_hud.hud.xyz")
            .replace("%1$s", &one_decimal(x))
            .replace("%2$s", &one_decimal(y))
            .replace("%3$s", &one_decimal(z)),
        translate("coords_hud.hud.facing").replace("%1$s", &translate(facing(yaw))),
    ]
}

/// A coordinate with one decimal; a small negative that rounds to zero is `0.0`, not `-0.0`.
fn one_decimal(v: f64) -> String {
    let text = format!("{v:.1}");
    if text == "-0.0" { "0.0".into() } else { text }
}

/// `/where`'s line: `12, 70, -4 in minecraft:the_nether`.
fn where_line(position: [f64; 3], dimension: &str) -> Text {
    let mut args = position
        .map(|axis| Text::literal(format!("{:.0}", axis.floor() + 0.0)))
        .to_vec();
    args.push(Text::literal(dimension));
    Text::translate("coords_hud.chat.where", args)
}

/// The box around lines whose widest is `width` GUI pixels: `[w, h]`.
pub fn size(width: f32, lines: usize) -> [f32; 2] {
    [width + 2.0 * PADDING, LINE * lines as f32 + PADDING]
}

fn own_command(command: &str) -> Option<(&'static str, Action)> {
    let name = command.split(' ').next().unwrap_or("");
    COMMANDS.into_iter().find(|(command, _)| *command == name)
}

fn player(host: &dyn ClientHost) -> Option<mod_api::EntityRef> {
    Some(host.local_player()?.entity())
}

impl Action {
    fn run(self, host: &mut dyn ClientHost) {
        let line = match self {
            Self::Toggle => {
                let shown = !host.setting_bool("shown").unwrap_or(true);
                host.set_setting(ID, "shown", if shown { "true" } else { "false" });
                let key = if host.setting_bool("shown").unwrap_or(true) != shown {
                    "coords_hud.chat.save_failed"
                } else if shown {
                    "coords_hud.chat.shown"
                } else {
                    "coords_hud.chat.hidden"
                };
                Text::translate(key, vec![])
            }
            Self::Where => player(host)
                .and_then(|entity| entity.position(host))
                .map_or_else(
                    || Text::translate("coords_hud.chat.no_world", vec![]),
                    |position| where_line(position, host.dimension()),
                ),
        };
        let _ = host.chat_line(line);
    }
}

#[derive(Default)]
struct CoordsHud;

#[mod_api::__subscriptions]
impl Hooks for CoordsHud {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        for setting in settings() {
            // Only a malformed spec is refused, and the tests check every spec.
            let _ = r.register_setting(setting);
        }
    }

    /// `/where` and `/coords` in the chat box's completions, as the game's own commands.
    fn register_client_commands(
        &self,
        host: &mut dyn ClientHost,
        event: &mut RegisterClientCommandsEvent<'_>,
    ) {
        if host.on(ID) {
            event
                .commands
                .extend(COMMANDS.map(|(name, _)| Command::new(name)));
        }
    }

    /// `/where` puts the position in chat; `/coords` hides or shows the box, and keeps it.
    fn command(&self, host: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        let action = match event.command {
            TOGGLE_ID => Some(Action::Toggle),
            WHERE_ID => Some(Action::Where),
            command => own_command(command).map(|(_, action)| action),
        };
        let Some(action) = action else {
            return Flow::Continue;
        };
        if !host.on(ID) {
            return Flow::Continue;
        }
        action.run(host);
        Flow::Cancel
    }

    /// The box in the top-left corner, below what the corner holds already; none while F3's debug
    /// screen takes the corner.
    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        if !host.on(ID) || !host.native_corner_shown(CORNER) {
            return;
        }
        if !host.setting_bool("shown").unwrap_or(true) {
            return;
        }
        let Some((position, [yaw, _])) =
            player(host).and_then(|entity| entity.position(host).zip(entity.rotation(host)))
        else {
            return;
        };
        let lines = lines(
            |key| host.translate(key).unwrap_or_else(|| key.to_owned()),
            position,
            yaw,
        );
        let draw = &mut *event.draw;
        let widest = lines.iter().map(|l| draw.text_width(l)).fold(0.0, f32::max);
        let [w, h] = size(widest, lines.len());
        let (bx, by) = event.corners.place(CORNER, w, h);
        draw.fill([bx, by, w, h], BACKGROUND);
        for (i, line) in lines.iter().enumerate() {
            draw.text(
                line,
                [bx + PADDING, by + PADDING + LINE * i as f32],
                INK,
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct TestHost {
        position: Option<[f64; 3]>,
        corner_shown: bool,
        shown: std::cell::Cell<Option<bool>>,
        disabled: bool,
        fail_save: bool,
        chat: Vec<Text>,
    }

    impl mod_api::Host for TestHost {
        fn backend(&self) -> Option<mod_api::BackendRef<'_>> {
            use mod_api::__private::game::BackendRefOf;
            Some(mod_api::BackendRef::of(self))
        }
    }
    impl mod_api::Backend for TestHost {}
    mod_api::impl_backend_areas!(TestHost, except(entities));
    mod_api::impl_host_areas!(TestHost, except(config));
    impl mod_api::ClientHost for TestHost {}
    mod_api::impl_client_host_areas!(TestHost, except(menus, network, client_view, config));

    impl mod_api::prelude::ConfigHost for TestHost {
        fn on(&self, _: &str) -> bool {
            !self.disabled
        }

        fn set_setting(&self, id: &str, key: &str, value: &str) {
            assert_eq!((id, key), (ID, "shown"));
            if !self.fail_save {
                self.shown.set(Some(value.parse().unwrap()));
            }
        }
        fn dimension(&self) -> &'static str {
            "minecraft:the_nether"
        }
    }
    impl mod_api::prelude::EntitiesBackend for TestHost {
        fn entity_position(&self, _: mod_api::EntityRef) -> Option<[f64; 3]> {
            self.position
        }
        fn entity_rotation(&self, _: mod_api::EntityRef) -> Option<[f32; 2]> {
            Some([0.0, 0.0])
        }
    }
    impl mod_api::prelude::MenusClientHost for TestHost {
        fn local_player(&self) -> Option<mod_api::PlayerRef> {
            self.position.map(|_| {
                let entity = mod_api::EntityRef::new(mod_api::WorldEpoch::new(1), 1);
                mod_api::__private::game::player_ref(entity, 1)
            })
        }
    }
    impl mod_api::prelude::ConfigClientHost for TestHost {
        fn setting_bool(&self, _: &str) -> Option<bool> {
            self.shown.get()
        }

        fn translate(&self, key: &str) -> Option<String> {
            Some(english(key))
        }
    }

    impl mod_api::prelude::ClientViewClientHost for TestHost {
        fn native_corner_shown(&self, _: Corner) -> bool {
            self.corner_shown
        }
    }

    impl mod_api::prelude::NetworkClientHost for TestHost {
        fn chat_line(&mut self, line: Text) -> Result<(), mod_api::TextFormError> {
            self.chat.push(line);
            Ok(())
        }
    }

    #[test]
    fn where_uses_the_local_player_and_a_translatable_reply() {
        use mod_api::text::TextContent;
        let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
        let mut host = TestHost {
            position: Some([12.5, 70.2, -3.25]),
            ..Default::default()
        };
        let mut event = CommandEvent {
            command: "where",
            cancelled: false,
        };
        let entry = entry();
        use mod_api::__private::game::Fields;
        assert!(matches!(
            entry.fields().hooks.command(&mut host, &mut event),
            Flow::Cancel
        ));
        assert_eq!(
            host.chat.pop(),
            Some(Text::translate(
                "coords_hud.chat.where",
                ["12", "70", "-4", "minecraft:the_nether"]
                    .map(Text::literal)
                    .to_vec()
            ))
        );
        host.position = None;
        assert!(matches!(
            CoordsHud.command(&mut host, &mut event),
            Flow::Cancel
        ));
        let TextContent::Translatable { key, .. } = &host.chat[0].content else {
            panic!("expected translation");
        };
        assert_eq!(key, "coords_hud.chat.no_world");
    }

    #[test]
    fn disabled_commands_pass_through_and_failed_toggles_keep_the_saved_value() {
        let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
        let mut host = TestHost {
            disabled: true,
            ..Default::default()
        };
        let mut event = CommandEvent {
            command: "coords",
            cancelled: false,
        };
        assert!(matches!(
            CoordsHud.command(&mut host, &mut event),
            Flow::Continue
        ));
        let mut commands = Vec::new();
        CoordsHud.register_client_commands(
            &mut host,
            &mut RegisterClientCommandsEvent {
                commands: &mut commands,
            },
        );
        assert!(commands.is_empty());
        assert!(host.chat.is_empty());

        host.disabled = false;
        CoordsHud.register_client_commands(
            &mut host,
            &mut RegisterClientCommandsEvent {
                commands: &mut commands,
            },
        );
        assert_eq!(
            commands
                .iter()
                .map(|command| command.usage.as_str())
                .collect::<Vec<_>>(),
            ["where", "coords"]
        );
        assert!(matches!(
            CoordsHud.command(&mut host, &mut event),
            Flow::Cancel
        ));
        assert_eq!(host.shown.get(), Some(false));
        host.fail_save = true;
        assert!(matches!(
            CoordsHud.command(&mut host, &mut event),
            Flow::Cancel
        ));
        assert_eq!(host.shown.get(), Some(false));
        assert_eq!(
            host.chat.pop(),
            Some(Text::translate("coords_hud.chat.save_failed", vec![]))
        );
    }

    #[test]
    fn binding_ids_and_chat_commands_use_the_same_actions() {
        let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
        for (command, binding) in [("coords", TOGGLE_ID), ("where", WHERE_ID)] {
            let play = |id| {
                let mut host = TestHost {
                    position: Some([12.5, 70.2, -3.25]),
                    ..Default::default()
                };
                let flow = CoordsHud.command(
                    &mut host,
                    &mut CommandEvent {
                        command: id,
                        cancelled: false,
                    },
                );
                assert!(matches!(flow, Flow::Cancel));
                (host.shown.get(), host.chat)
            };
            assert_eq!(play(command), play(binding));
        }
    }

    #[test]
    fn hud_only_draws_for_a_visible_panel_in_a_free_corner_with_a_player() {
        use mod_api::{Corners, DrawContext};
        #[derive(Default)]
        struct Draw(Vec<[f32; 4]>);
        impl DrawContext for Draw {
            fn fill(&mut self, rect: [f32; 4], argb: u32) {
                assert_eq!(argb, BACKGROUND);
                self.0.push(rect);
            }

            fn text_width(&self, _: &str) -> f32 {
                100.0
            }

            fn text(&mut self, _: &str, _: [f32; 2], _: u32, _: bool) {}
        }
        let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
        let mut host = TestHost::default();
        for (corner, shown, position, expected) in [
            (true, Some(true), None, vec![]),
            (false, Some(true), Some([0.0; 3]), vec![]),
            (true, Some(false), Some([0.0; 3]), vec![]),
            (true, None, Some([0.0; 3]), vec![[2.0, 2.0, 104.0, 22.0]]),
        ] {
            host.corner_shown = corner;
            host.shown.set(shown);
            host.position = position;
            let mut draw = Draw::default();
            let mut corners = Corners::new(320.0, 240.0, 0.0);
            let mut event = RenderGuiPostEvent {
                draw: &mut draw,
                corners: &mut corners,
            };
            CoordsHud.render_gui_post(&host, &mut event);
            assert_eq!(draw.0, expected);
        }
    }

    #[test]
    fn every_setting_is_one_the_game_takes() {
        for setting in settings() {
            assert_eq!(setting.check(), Ok(()), "{}", setting.key);
        }
    }

    #[test]
    fn reads_the_file_earlier_versions_wrote() {
        // 1.x and 2.x wrote `true`/`false`, and read anything but `false` as shown.
        let [shown] = settings();
        use mod_api::SettingValue::Toggle;
        assert_eq!(shown.read(None), Toggle(true), "shown, as 2.0.0");
        assert_eq!(shown.read(Some("true")), Toggle(true));
        assert_eq!(shown.read(Some("false\n")), Toggle(false));
        assert_eq!(shown.read(Some("maybe")), Toggle(true));
        assert_eq!(shown.store(Toggle(false)).as_deref(), Some("false"));
        assert_eq!(shown.store(Toggle(true)).as_deref(), Some("true"));
    }

    #[test]
    fn facing_follows_vanilla_yaw() {
        assert_eq!(facing(0.0), "coords_hud.direction.south");
        assert_eq!(facing(90.0), "coords_hud.direction.west");
        assert_eq!(facing(-180.0), "coords_hud.direction.north");
        assert_eq!(facing(-90.0), "coords_hud.direction.east");
        assert_eq!(facing(314.0), "coords_hud.direction.east");
    }

    #[test]
    fn facing_turns_at_the_half_way_yaws() {
        // Direction.fromYRot: each side owns 90 degrees centred on its own yaw, so it
        // changes half way (45, 135, 225, 315), the half way yaw itself going to the next.
        let south = "coords_hud.direction.south";
        let (west, north, east) = (
            "coords_hud.direction.west",
            "coords_hud.direction.north",
            "coords_hud.direction.east",
        );
        for (yaw, side) in [
            (44.9, south),
            (45.0, west),
            (134.9, west),
            (135.0, north),
            (224.9, north),
            (225.0, east),
            (314.9, east),
            (315.0, south),
            (-44.9, south),
            (-45.0, south),
            (-45.1, east),
            (-135.0, east),
            (-135.1, north),
        ] {
            assert_eq!(facing(yaw), side, "yaw {yaw}");
        }
    }

    fn english(key: &str) -> String {
        let lang: mod_api::serde_json::Value =
            mod_api::serde_json::from_str(include_str!("../assets/coords_hud/lang/en_us.json"))
                .unwrap();
        lang[key].as_str().unwrap().to_owned()
    }

    #[test]
    fn lines_read_as_the_webassembly_mods() {
        assert_eq!(
            lines(english, [12.5, 64.0, -3.25], 180.0),
            ["XYZ 12.5 / 64.0 / -3.2", "Facing North (-Z)"]
        );
    }

    #[test]
    fn a_coordinate_just_below_zero_is_never_written_as_negative_zero() {
        assert_eq!(
            lines(english, [-0.04, 64.0, -0.04], 0.0)[0],
            "XYZ 0.0 / 64.0 / 0.0"
        );
        assert_eq!(
            lines(english, [-0.06, 64.0, -3.25], 0.0)[0],
            "XYZ -0.1 / 64.0 / -3.2"
        );
        assert_eq!(
            where_line([-0.0, 70.0, -0.0], "minecraft:overworld"),
            Text::translate(
                "coords_hud.chat.where",
                ["0", "70", "0", "minecraft:overworld"]
                    .map(Text::literal)
                    .to_vec()
            )
        );
    }

    #[test]
    fn the_box_is_as_2_0_0_laid_it_out() {
        // 2.0.0: the widest line plus 4, 10 per line plus 2, text 2 in.
        assert_eq!(size(100.0, 2), [104.0, 22.0]);
        assert_eq!(CORNER, Corner::TopLeft);
    }

    #[test]
    fn only_its_own_commands_are_taken() {
        assert_eq!(own_command("where").map(|(name, _)| name), Some("where"));
        assert_eq!(own_command("coords").map(|(name, _)| name), Some("coords"));
        assert_eq!(
            own_command("where now").map(|(name, _)| name),
            Some("where")
        );
        assert_eq!(own_command("coordsx").map(|(name, _)| name), None);
        assert_eq!(own_command("tp 0 0 0").map(|(name, _)| name), None);
        assert_eq!(own_command("").map(|(name, _)| name), None);
    }
}
