//! A closing save takes input outside the normal screen and gameplay loops.
//! Only keep the last drawn controls here. The closing save owns every decision.
use super::{Game, loading_frame};
use horizon_client::{
    Result,
    gamepad::Button,
    hud::{HudBatch, rgba},
    text::Text,
    ui, widgets,
};
use horizon_hooks::native::data::{DataStage, SaveState, SaveStatus};
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{KeyCode, PhysicalKey},
};

const WAIT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Choice {
    Retry,
    Menu,
    Discard,
    Confirm,
    Cancel,
}

impl Choice {
    fn label(self) -> Text {
        Text::tr(
            match self {
                Self::Retry => "horizon.native_save.retry",
                Self::Menu => "horizon.native_save.menu",
                Self::Discard => "horizon.native_save.discard",
                Self::Confirm => "horizon.native_save.confirm",
                Self::Cancel => "gui.cancel",
            },
            &[],
        )
    }
}

fn reason(stage: DataStage) -> Text {
    Text::tr(
        match stage {
            DataStage::Binding => "horizon.native_save.binding",
            DataStage::Busy => "horizon.native_save.busy",
            DataStage::Worker => "horizon.native_save.worker",
            DataStage::Path => "horizon.native_save.path",
            DataStage::Probe => "horizon.native_save.probe",
            DataStage::Limit => "horizon.native_save.limit",
            DataStage::Read => "horizon.native_save.read",
            DataStage::Create => "horizon.native_save.create",
            DataStage::Write => "horizon.native_save.write",
            DataStage::Sync => "horizon.native_save.sync",
            DataStage::Close => "horizon.native_save.close",
            DataStage::Replace => "horizon.native_save.replace",
        },
        &[],
    )
}

fn pending(status: SaveStatus) -> Text {
    Text::tr(
        "horizon.native_save.pending",
        &[&status.files, &status.snapshots],
    )
}

fn wait(status: SaveStatus) -> Option<Text> {
    (status.stalled_ms >= WAIT_MS).then(|| {
        Text::tr(
            "horizon.native_save.waiting",
            &[&(status.stalled_ms / 1000)],
        )
    })
}

fn title(status: SaveStatus, world_saved: bool, confirm: bool) -> Text {
    Text::tr(
        if confirm {
            "horizon.native_save.question"
        } else if status.error.is_none() {
            "horizon.native_save.saving"
        } else if world_saved {
            "horizon.native_save.world_saved"
        } else {
            "horizon.native_save.failed"
        },
        &[],
    )
}

#[derive(Default)]
pub(super) struct Dialog {
    buttons: Vec<(Choice, [f32; 4])>,
    focus: usize,
    hover: Option<usize>,
    scale: f32,
    pub(super) wait_for_release: bool,
}

impl Dialog {
    pub(super) fn ready_for_pad(&mut self) -> bool {
        !std::mem::take(&mut self.wait_for_release) && !self.buttons.is_empty()
    }

    fn layout(&mut self, status: SaveStatus, confirm: bool, allow_discard: bool, hud: &HudBatch) {
        use Choice::*;
        // Close is irreversible. Drop the previous frame's targets even if the worker stalls.
        if status.state != SaveState::Open {
            *self = Self::default();
            return;
        }
        let mut choices = Vec::new();
        if confirm {
            choices.push(Cancel);
            if allow_discard && !status.active {
                choices.push(Confirm);
            }
        } else if status.error.is_some() || status.stalled_ms >= WAIT_MS {
            if status.error.is_some() && status.retryable && !status.active {
                choices.push(Retry);
            }
            choices.push(Menu);
            if allow_discard {
                choices.push(Discard);
            }
        }
        // Keep the first row fixed when a wait time or a wrapped line appears.
        let w = (hud.width - 16.).clamp(1., 260.);
        let x = ((hud.width - w) / 2.).floor();
        let top = (hud.height / 2.).floor() + 16.;
        let buttons: Vec<_> = choices
            .into_iter()
            .enumerate()
            .map(|(i, choice)| (choice, [x, top + i as f32 * 24., w, 20.]))
            .collect();
        if self.buttons != buttons || self.scale != hud.scale {
            self.buttons = buttons;
            self.scale = hud.scale;
            self.focus = 0;
            self.hover = None;
        }
    }

    fn choose(&mut self, index: usize) -> Option<Choice> {
        let choice = self.buttons.get(index)?.0;
        // A second event in the same frame cannot accept a new prompt.
        *self = Self::default();
        Some(choice)
    }

    fn pad(&mut self, button: Button) -> Option<Choice> {
        let n = self.buttons.len();
        if n == 0 {
            return None;
        }
        // Never activate a hidden keyboard focus after the mouse moved elsewhere.
        if self.hover.take().is_some_and(|hover| hover != self.focus) && button == Button::South {
            return None;
        }
        match button {
            Button::South => return self.choose(self.focus),
            Button::East => {
                let back = self
                    .buttons
                    .iter()
                    .position(|(choice, _)| matches!(choice, Choice::Menu | Choice::Cancel))?;
                return self.choose(back);
            }
            Button::DPadUp | Button::DPadLeft => self.focus = (self.focus + n - 1) % n,
            Button::DPadDown | Button::DPadRight => self.focus = (self.focus + 1) % n,
            _ => {}
        }
        None
    }
}

impl Game<'_> {
    pub(super) fn native_save_pad(&mut self, button: Button) -> Option<Choice> {
        self.native_save_dialog.pad(button)
    }

    pub(super) fn native_save_input(&mut self, event: &WindowEvent) -> Option<Choice> {
        let dialog = &mut self.native_save_dialog;
        match event {
            WindowEvent::CursorMoved { position, .. } if !dialog.buttons.is_empty() => {
                let cursor = (
                    position.x as f32 / dialog.scale,
                    position.y as f32 / dialog.scale,
                );
                dialog.hover = dialog
                    .buttons
                    .iter()
                    .position(|&(_, [x, y, w, h])| ui::hovered(cursor, x, y, w, h));
                None
            }
            WindowEvent::CursorLeft { .. } | WindowEvent::Focused(false) => {
                dialog.hover = None;
                dialog.focus = 0;
                None
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => dialog.choose(dialog.hover?),
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                let PhysicalKey::Code(key) = event.physical_key else {
                    return None;
                };
                dialog.pad(match key {
                    KeyCode::Escape => Button::East,
                    KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => Button::South,
                    KeyCode::ArrowUp | KeyCode::ArrowLeft => Button::DPadUp,
                    KeyCode::Tab if self.modifiers.shift_key() => Button::DPadUp,
                    KeyCode::Tab | KeyCode::ArrowDown | KeyCode::ArrowRight => Button::DPadDown,
                    _ => return None,
                })
            }
            _ => None,
        }
    }

    pub(super) fn render_native_save(
        &mut self,
        status: SaveStatus,
        world_saved: bool,
        confirm: bool,
        allow_discard: bool,
    ) -> Result<()> {
        let size = self
            .renderer
            .as_ref()
            .map_or([1280, 720], |r| [r.config.width, r.config.height]);
        let mut hud = HudBatch::new(size, self.settings.gui_scale_inputs());
        let atlas = &self.gui.atlas;
        let confirm = confirm && status.state == SaveState::Open;
        let heading = title(status, world_saved, confirm);
        let mut message = vec![heading.bold()];
        if confirm {
            if world_saved {
                message.push(Text::tr("horizon.native_save.keep_world", &[]));
            }
            message.push(Text::tr("horizon.native_save.warning", &[]));
        } else if let Some(stage) = status.error {
            message.push(reason(stage));
            if !status.retryable {
                message.push(Text::tr("horizon.native_save.permanent", &[]));
            }
        }
        message.push(pending(status));
        message.extend(wait(status));
        widgets::begin_screen(|| {
            let name = if confirm {
                "saving/confirm"
            } else {
                "saving/map"
            };
            widgets::ScreenInfo::new(
                name,
                message
                    .iter()
                    .map(Text::plain)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        });

        let dialog = &mut self.native_save_dialog;
        dialog.layout(status, confirm, allow_discard, &hud);
        hud.fill(atlas, 0., 0., hud.width, hud.height, rgba(13, 14, 19, 255));
        let lines: Vec<_> = message
            .iter()
            .flat_map(|text| atlas.font.split_lines(text, (hud.width - 16.).max(1.)))
            .collect();
        let mut y = (hud.height / 2.).floor() - lines.len() as f32 * 12.;
        for (line, _) in lines {
            let x = ((hud.width - atlas.font.width_text(&line)) / 2.).floor();
            hud.text_styled(atlas, &line, x, y, u32::MAX, true);
            y += 12.;
        }
        for (i, &(choice, [x, y, w, h])) in dialog.buttons.iter().enumerate() {
            let label = choice.label();
            let focused = i == dialog.hover.unwrap_or(dialog.focus);
            match choice {
                Choice::Cancel | Choice::Menu => {
                    let action = if choice == Choice::Cancel {
                        widgets::Action::Cancel
                    } else {
                        widgets::Action::Back
                    };
                    ui::action_button(&mut hud, atlas, action, x, y, w, h, &label, true, focused);
                }
                _ => ui::button(&mut hud, atlas, x, y, w, h, &label, true, focused),
            }
        }
        if let Some(renderer) = &mut self.renderer {
            renderer.render(&loading_frame(&hud))?;
        }
        self.frames += 1;
        widgets::end_frame(self.frames);
        Ok(())
    }

    pub(super) fn native_save_indicator(&self, hud: &mut HudBatch, status: SaveStatus) {
        if !status.pending() && status.error.is_none() {
            return;
        }
        let atlas = &self.gui.atlas;
        let mut message = vec![title(status, false, false), pending(status)];
        if let Some(stage) = status.error {
            message.push(reason(stage));
            let key = if status.retryable {
                "horizon.native_save.hint"
            } else {
                "horizon.native_save.permanent"
            };
            message.push(Text::tr(key, &[]));
        }
        message.extend(wait(status));
        let mut y = 5.;
        for text in message {
            for (line, _) in atlas.font.split_lines(&text, (hud.width - 12.).max(1.)) {
                hud.fill(
                    atlas,
                    3.,
                    y - 2.,
                    atlas.font.width_text(&line) + 4.,
                    11.,
                    rgba(13, 14, 19, 230),
                );
                hud.text_styled(atlas, &line, 5., y, u32::MAX, true);
                y += 11.;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_save_confirmation_starts_and_resets_on_cancel() {
        let mut dialog = Dialog::default();
        let hud = HudBatch::scratch([320, 240]);
        let status = SaveStatus {
            files: 1,
            error: Some(DataStage::Write),
            retryable: true,
            ..Default::default()
        };
        dialog.layout(status, false, true, &hud);
        dialog.pad(Button::DPadUp);
        assert_eq!(dialog.pad(Button::South), Some(Choice::Discard));
        assert_eq!(dialog.pad(Button::South), None);
        dialog.layout(status, true, true, &hud);
        assert_eq!(dialog.pad(Button::South), Some(Choice::Cancel));
        dialog.layout(status, true, true, &hud);
        dialog.pad(Button::DPadDown);
        assert_eq!(dialog.pad(Button::East), Some(Choice::Cancel));
        dialog.layout(status, true, true, &hud);
        dialog.pad(Button::DPadDown);
        assert_eq!(dialog.pad(Button::South), Some(Choice::Confirm));
    }

    #[test]
    fn native_save_closing_removes_menu_even_after_five_seconds() {
        let mut dialog = Dialog::default();
        let hud = HudBatch::scratch([320, 240]);
        let mut status = SaveStatus {
            stalled_ms: 5_000,
            ..Default::default()
        };
        dialog.layout(status, false, false, &hud);
        assert!(!dialog.buttons.is_empty());
        status.state = SaveState::Closing;
        dialog.layout(status, false, false, &hud);
        assert!(dialog.buttons.is_empty());
        assert_eq!(dialog.pad(Button::East), None);
    }

    #[test]
    fn native_save_active_operation_blocks_retry_and_confirmation() {
        let mut dialog = Dialog::default();
        let hud = HudBatch::scratch([320, 240]);
        let mut status = SaveStatus {
            active: true,
            stalled_ms: WAIT_MS - 1,
            ..Default::default()
        };
        dialog.layout(status, false, false, &hud);
        assert_eq!(dialog.pad(Button::South), None);
        status.stalled_ms = WAIT_MS;
        dialog.layout(status, false, false, &hud);
        assert_eq!(dialog.pad(Button::South), Some(Choice::Menu));
        status.error = Some(DataStage::Sync);
        status.retryable = true;
        dialog.layout(status, false, false, &hud);
        assert_eq!(dialog.pad(Button::South), Some(Choice::Menu));
        dialog.layout(status, true, true, &hud);
        dialog.pad(Button::DPadDown);
        assert_eq!(dialog.pad(Button::South), Some(Choice::Cancel));
    }
}
