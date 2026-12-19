//! Convert emoji clusters to grid cells after VT decoding. The PTY stream,
//! control sequences, and original characters used by copy/search stay intact.
use alacritty_terminal::{
    event::EventListener,
    index::Column,
    term::{cell::Flags, TermMode},
    vte::ansi::*,
    Term,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct GridInput<'a, T>(pub &'a mut Term<T>, pub &'a mut super::keyboard::Keyboard);

// Delegate VT operations to Alacritty. Adapt printable input and keyboard negotiation.
// Check this list when upgrading alacritty_terminal or vte.
macro_rules! forward {
    ($($method:ident($($arg:ident: $ty:ty),*);)*) => {$(
        fn $method(&mut self, $($arg:$ty),*) {
            self.0.$method($($arg),*)
        }
    )*}
}

impl<T: EventListener> Handler for GridInput<'_, T> {
    #[inline]
    fn input(&mut self, c: char) {
        // Keep ASCII and ordinary CJK on the normal hot path.
        if matches!(c, '\u{fe0f}' | '\u{20e3}' | '\u{2300}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}')
            && extend(self.0, c)
        {
            return;
        }
        self.0.input(c);
    }

    fn reset_state(&mut self) {
        self.1.reset();
        self.0.reset_state();
    }
    fn report_keyboard_mode(&mut self) {
        self.1.report(*self.0.mode());
    }
    fn push_keyboard_mode(&mut self, flags: KeyboardModes) {
        self.1.stack(*self.0.mode()).push(flags);
    }
    fn pop_keyboard_modes(&mut self, count: u16) {
        self.1.stack(*self.0.mode()).pop(count);
    }
    fn set_keyboard_mode(&mut self, flags: KeyboardModes, how: KeyboardModesApplyBehavior) {
        self.1.stack(*self.0.mode()).set(flags, how);
    }

    forward! {
        set_title(a: Option<String>);
        set_cursor_style(a: Option<CursorStyle>);
        set_cursor_shape(a: CursorShape);
        goto(a: i32, b: usize);
        goto_line(a: i32);
        goto_col(a: usize);
        insert_blank(a: usize);
        move_up(a: usize);
        move_down(a: usize);
        identify_terminal(a: Option<char>);
        device_status(a: usize);
        move_forward(a: usize);
        move_backward(a: usize);
        move_down_and_cr(a: usize);
        move_up_and_cr(a: usize);
        put_tab(a: u16);
        backspace();
        carriage_return();
        linefeed();
        bell();
        substitute();
        newline();
        set_horizontal_tabstop();
        scroll_up(a: usize);
        scroll_down(a: usize);
        insert_blank_lines(a: usize);
        delete_lines(a: usize);
        erase_chars(a: usize);
        delete_chars(a: usize);
        move_backward_tabs(a: u16);
        move_forward_tabs(a: u16);
        save_cursor_position();
        restore_cursor_position();
        clear_line(a: LineClearMode);
        clear_screen(a: ClearMode);
        clear_tabs(a: TabulationClearMode);
        set_tabs(a: u16);
        reverse_index();
        terminal_attribute(a: Attr);
        set_mode(a: Mode);
        unset_mode(a: Mode);
        report_mode(a: Mode);
        set_private_mode(a: PrivateMode);
        unset_private_mode(a: PrivateMode);
        report_private_mode(a: PrivateMode);
        set_scrolling_region(a: usize, b: Option<usize>);
        set_keypad_application_mode();
        unset_keypad_application_mode();
        set_active_charset(a: CharsetIndex);
        configure_charset(a: CharsetIndex, b: StandardCharset);
        set_color(a: usize, b: Rgb);
        dynamic_color_sequence(a: String, b: usize, c: &str);
        reset_color(a: usize);
        clipboard_store(a: u8, b: &[u8]);
        clipboard_load(a: u8, b: &str);
        decaln();
        push_title();
        pop_title();
        text_area_size_pixels();
        text_area_size_chars();
        set_hyperlink(a: Option<Hyperlink>);
        set_modify_other_keys(a: ModifyOtherKeys);
        report_modify_other_keys();
        set_scp(a: ScpCharPath, b: ScpUpdateMode);
    }
}

fn extend<T: EventListener>(term: &mut Term<T>, c: char) -> bool {
    let cursor = &term.grid().cursor;
    let mut point = cursor.point;
    if !cursor.input_needs_wrap {
        if point.column.0 == 0 {
            return false;
        }
        point.column -= 1;
    }
    if point.column.0 > 0 && term.grid()[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
        point.column -= 1;
    }
    let base = &term.grid()[point];
    let marks = base.zerowidth().unwrap_or_default();
    // The cell itself keeps the partial cluster across PTY read boundaries.
    if !matches!(c,'\u{fe0f}'|'\u{20e3}'|'\u{1f3fb}'..='\u{1f3ff}'|'\u{1f1e6}'..='\u{1f1ff}')
        && marks.last() != Some(&'\u{200d}')
    {
        return false;
    }
    if marks.len() > 32 {
        return false;
    }
    let mut cluster = String::with_capacity(32);
    cluster.push(base.c);
    cluster.extend(marks);
    cluster.push(c);
    // Some prefixes (e.g. woman + ZWJ + heart) only reach their final width
    // when a following VS16 arrives. A single grapheme joined to an existing
    // wide emoji must not advance the cursor while awaiting that selector.
    let joined = base.flags.contains(Flags::WIDE_CHAR) && marks.last() == Some(&'\u{200d}');
    if cluster.graphemes(true).nth(1).is_some() || (!joined && cluster.width() != 2) {
        return false;
    }
    if base.flags.contains(Flags::WIDE_CHAR) {
        term.grid_mut()[point].push_zerowidth(c);
        return true;
    }

    // A variation selector, keycap or flag may promote a narrow base to two
    // columns. Let the terminal handle insertion, scrolling and pending wraps.
    if cursor.input_needs_wrap {
        if !term.mode().contains(TermMode::LINE_WRAP) {
            return false;
        }
        let mut glyph = base.clone();
        let old = &mut term.grid_mut()[point];
        *old = Default::default();
        old.flags.insert(Flags::LEADING_WIDE_CHAR_SPACER);
        // Trigger the normal pending wrap, including scrolling on the last row.
        term.input(' ');
        point = term.grid().cursor.point;
        point.column = Column(0);
        glyph.flags.remove(Flags::WRAPLINE);
        term.grid_mut()[point] = glyph;
    }
    term.input(' ');
    term.grid_mut()[point.line][point.column + 1]
        .flags
        .insert(Flags::WIDE_CHAR_SPACER);
    let glyph = &mut term.grid_mut()[point];
    glyph.flags.insert(Flags::WIDE_CHAR);
    glyph.push_zerowidth(c);
    true
}
