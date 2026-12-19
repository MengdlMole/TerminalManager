//! Kitty progressive enhancement flag 1. Never acknowledge flags we cannot emit.
use super::Write;
use alacritty_terminal::{
    term::TermMode,
    vte::ansi::{KeyboardModes, KeyboardModesApplyBehavior},
};
use std::{collections::VecDeque, sync::mpsc::SyncSender};

#[derive(Default)]
pub(super) struct Stack {
    current: bool,
    saved: VecDeque<bool>,
}

impl Stack {
    pub fn push(&mut self, flags: KeyboardModes) {
        if self.saved.len() == 32 {
            self.saved.pop_front();
        }
        self.saved.push_back(self.current);
        self.set(flags, KeyboardModesApplyBehavior::Replace);
    }

    pub fn pop(&mut self, count: u16) {
        for _ in 0..count {
            let Some(previous) = self.saved.pop_back() else {
                self.current = false;
                break;
            };
            self.current = previous;
        }
    }

    pub fn set(&mut self, flags: KeyboardModes, how: KeyboardModesApplyBehavior) {
        let requested = flags.contains(KeyboardModes::DISAMBIGUATE_ESC_CODES);
        match how {
            KeyboardModesApplyBehavior::Replace => self.current = requested,
            KeyboardModesApplyBehavior::Union => self.current |= requested,
            KeyboardModesApplyBehavior::Difference => self.current &= !requested,
        }
    }
}

pub(super) struct Keyboard {
    screens: [Stack; 2],
    input: SyncSender<Write>,
}

impl Keyboard {
    pub fn new(input: SyncSender<Write>) -> Self {
        Self {
            screens: Default::default(),
            input,
        }
    }

    pub fn reset(&mut self) {
        self.screens = Default::default();
    }

    pub fn stack(&mut self, mode: TermMode) -> &mut Stack {
        &mut self.screens[usize::from(mode.contains(TermMode::ALT_SCREEN))]
    }

    fn enabled(&self, mode: TermMode) -> bool {
        self.screens[usize::from(mode.contains(TermMode::ALT_SCREEN))].current
    }

    pub fn mode(&self, mut mode: TermMode) -> TermMode {
        mode.set(TermMode::DISAMBIGUATE_ESC_CODES, self.enabled(mode));
        mode
    }

    pub fn report(&self, mode: TermMode) {
        let flags = u8::from(self.enabled(mode));
        let _ = self
            .input
            .try_send(Write::Response(format!("\x1b[?{flags}u")));
    }
}
