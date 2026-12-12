#![cfg(any(target_os = "horizon", test))]

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyboard_result_goes_only_to_the_requested_field() {
        let mut keyboard = ModTextKeyboard::default();
        assert!(keyboard.request(2, "-128"));
        assert!(keyboard.has_pending());
        assert!(!keyboard.request(3, "other"));
        keyboard.run(|initial| {
            assert_eq!(initial, "-128");
            Some(String::new())
        });
        assert!(!keyboard.has_pending());
        assert_eq!(keyboard.take(3), None);
        assert_eq!(keyboard.take(2), Some(String::new()));
        assert_eq!(keyboard.take(2), None);

        assert!(keyboard.request(3, "keep"));
        keyboard.run(|_| None);
        assert_eq!(keyboard.take(3), None);
    }
}
/// At most one applet request and one reply for the current mod screen.
#[derive(Default)]
pub(in crate::game) struct ModTextKeyboard {
    pending: Option<(u32, String)>,
    reply: Option<(u32, String)>,
}

impl ModTextKeyboard {
    pub(super) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(in crate::game) fn request(&mut self, field: u32, text: &str) -> bool {
        if self.has_pending() {
            return false;
        }
        self.reply = None;
        self.pending = Some((field, text.to_owned()));
        true
    }

    pub(in crate::game) fn run(&mut self, show: impl FnOnce(&str) -> Option<String>) {
        if let Some((field, text)) = self.pending.take() {
            self.reply = show(&text).map(|text| (field, text));
        }
    }

    pub(in crate::game) fn take(&mut self, field: u32) -> Option<String> {
        if self.reply.as_ref().is_some_and(|(id, _)| *id == field) {
            return self.reply.take().map(|(_, text)| text);
        }
        None
    }
}

#[cfg(target_os = "horizon")]
impl super::Game<'_> {
    pub(super) fn poll_mod_text_keyboard(&mut self) {
        if self.mod_screen().is_none() {
            *self.ui.mod_text_keyboard.get_mut() = ModTextKeyboard::default();
        } else if self.focused {
            self.ui
                .mod_text_keyboard
                .get_mut()
                .run(horizon_nx::software_keyboard);
        }
    }
}
