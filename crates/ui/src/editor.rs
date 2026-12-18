//! A minimal multiline text editor for the transcript panel (S8).
//!
//! gpui-component cannot be used with gpui 0.3.0 (it needs `gpui-pre =0.3.16`,
//! see L3), so the editing logic lives here as pure functions: insert, newline,
//! backspace/delete, cursor movement across lines and UTF-8 safe indices. The
//! GPUI view only draws the text and feeds key events to this type.

/// Text plus a cursor position, both in characters (not bytes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextEditor {
    text: String,
    /// Cursor position as a character index in `0..=char_count`.
    cursor: usize,
}

impl TextEditor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an editor with `text`; the cursor starts at the end.
    pub fn with_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the whole text (a new dictation) and puts the cursor at the end.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.chars().count();
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Moves the cursor, clamped to the valid range.
    pub fn set_cursor(&mut self, cursor: usize) {
        self.cursor = cursor.min(self.char_count());
    }

    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }

    /// Inserts text at the cursor and advances it.
    pub fn insert_str(&mut self, insert: &str) {
        let byte = self.byte_offset(self.cursor);
        self.text.insert_str(byte, insert);
        self.cursor += insert.chars().count();
    }

    pub fn newline(&mut self) {
        self.insert_str("\n");
    }

    /// Removes the character before the cursor, joining lines at a line start.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let previous = self.cursor - 1;
        let start = self.byte_offset(previous);
        let end = self.byte_offset(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor = previous;
    }

    /// Removes the character at the cursor, joining lines at a line end.
    pub fn delete(&mut self) {
        if self.cursor >= self.char_count() {
            return;
        }
        let start = self.byte_offset(self.cursor);
        let end = self.byte_offset(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.char_count());
    }

    /// Moves to the start of the current line.
    pub fn move_home(&mut self) {
        self.cursor = self.line_start(self.cursor);
    }

    /// Moves to the end of the current line (before its newline).
    pub fn move_end(&mut self) {
        self.cursor = self.line_end(self.cursor);
    }

    /// Moves one line up, keeping the column when possible.
    pub fn move_up(&mut self) {
        let start = self.line_start(self.cursor);
        if start == 0 {
            return;
        }
        let column = self.cursor - start;
        let previous_end = start - 1;
        let previous_start = self.line_start(previous_end);
        self.cursor = (previous_start + column).min(previous_end);
    }

    /// Moves one line down, keeping the column when possible.
    pub fn move_down(&mut self) {
        let end = self.line_end(self.cursor);
        if end >= self.char_count() {
            return;
        }
        let column = self.cursor - self.line_start(self.cursor);
        let next_start = end + 1;
        let next_end = self.line_end(next_start);
        self.cursor = (next_start + column).min(next_end);
    }

    /// Logical `(line, column)` of the cursor, both zero-based.
    pub fn line_column(&self) -> (usize, usize) {
        let start = self.line_start(self.cursor);
        let line = self.text[..self.byte_offset(start)].matches('\n').count();
        (line, self.cursor - start)
    }

    /// Byte offset of the cursor; used by the view to split the text.
    pub fn cursor_byte(&self) -> usize {
        self.byte_offset(self.cursor)
    }

    /// Moves the cursor to a byte index of the text.
    ///
    /// S13: a click lands on a glyph, and the text layout reports byte indices,
    /// while the editor counts characters. An index inside a character floors to
    /// its start and an index past the end stops at the end.
    pub fn set_cursor_byte(&mut self, byte: usize) {
        let mut byte = byte.min(self.text.len());
        while byte > 0 && !self.text.is_char_boundary(byte) {
            byte -= 1;
        }
        self.cursor = self.text[..byte].chars().count();
    }

    /// Byte offset where each logical line starts, in order.
    ///
    /// S13: the text is shaped one logical line at a time, and each shaped line
    /// counts bytes from its own start; the view adds these offsets.
    pub fn line_start_bytes(&self) -> Vec<usize> {
        let mut starts = vec![0];
        for (byte, character) in self.text.char_indices() {
            if character == '\n' {
                starts.push(byte + 1);
            }
        }
        starts
    }

    fn byte_offset(&self, char_index: usize) -> usize {
        if char_index >= self.char_count() {
            return self.text.len();
        }
        self.text
            .char_indices()
            .nth(char_index)
            .map_or(self.text.len(), |(byte, _)| byte)
    }

    fn line_start(&self, char_index: usize) -> usize {
        let mut index = char_index.min(self.char_count());
        while index > 0 {
            let previous = self.byte_offset(index - 1);
            if self.text[previous..].starts_with('\n') {
                break;
            }
            index -= 1;
        }
        index
    }

    fn line_end(&self, char_index: usize) -> usize {
        let mut index = char_index.min(self.char_count());
        while index < self.char_count() {
            let byte = self.byte_offset(index);
            if self.text[byte..].starts_with('\n') {
                break;
            }
            index += 1;
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, cursor: usize) -> TextEditor {
        let mut editor = TextEditor::with_text(text);
        editor.set_cursor(cursor);
        editor
    }

    #[test]
    fn typing_inserts_at_the_cursor_and_advances_it() {
        let mut editor = at("hola", 2);
        editor.insert_str("X");
        assert_eq!(editor.text(), "hoXla");
        assert_eq!(editor.cursor(), 3);
    }

    #[test]
    fn starts_with_the_cursor_at_the_end() {
        let editor = TextEditor::with_text("hola");
        assert_eq!(editor.cursor(), 4);
        assert_eq!(editor.line_column(), (0, 4));
    }

    #[test]
    fn newline_splits_the_line() {
        let mut editor = at("hola", 2);
        editor.newline();
        assert_eq!(editor.text(), "ho\nla");
        assert_eq!(editor.line_column(), (1, 0));
    }

    #[test]
    fn backspace_at_line_start_joins_lines() {
        let mut editor = at("uno\ndos", 4);
        editor.backspace();
        assert_eq!(editor.text(), "unodos");
        assert_eq!(editor.cursor(), 3);
        assert_eq!(editor.line_column(), (0, 3));
    }

    #[test]
    fn delete_at_line_end_joins_lines() {
        let mut editor = at("uno\ndos", 3);
        editor.delete();
        assert_eq!(editor.text(), "unodos");
        assert_eq!(editor.cursor(), 3);
    }

    #[test]
    fn backspace_and_delete_do_nothing_at_the_edges() {
        let mut editor = at("hola", 0);
        editor.backspace();
        assert_eq!(editor.text(), "hola");
        editor.set_cursor(4);
        editor.delete();
        assert_eq!(editor.text(), "hola");
    }

    #[test]
    fn arrows_stay_in_bounds() {
        let mut editor = at("hi", 0);
        editor.move_left();
        assert_eq!(editor.cursor(), 0);
        editor.move_right();
        editor.move_right();
        editor.move_right();
        assert_eq!(editor.cursor(), 2);
    }

    #[test]
    fn up_and_down_keep_the_column_and_clamp_on_short_lines() {
        let mut editor = at("abcd\nxy\nabcdef", 2);
        editor.move_down();
        assert_eq!(editor.cursor(), 7);
        assert_eq!(editor.line_column(), (1, 2));
        editor.move_down();
        assert_eq!(editor.cursor(), 10);
        assert_eq!(editor.line_column(), (2, 2));
        editor.move_up();
        assert_eq!(editor.cursor(), 7);
        editor.move_up();
        assert_eq!(editor.cursor(), 2);
        editor.move_up();
        assert_eq!(editor.cursor(), 2);
        editor.set_cursor(9);
        editor.move_down();
        assert_eq!(editor.cursor(), 9);
    }

    #[test]
    fn up_from_a_long_line_stops_at_the_previous_line_end() {
        let mut editor = at("ab\ncdef", 7);
        editor.move_up();
        assert_eq!(editor.cursor(), 2);
    }

    #[test]
    fn home_and_end_are_line_aware() {
        let mut editor = at("uno\ndos", 5);
        editor.move_home();
        assert_eq!(editor.cursor(), 4);
        editor.move_end();
        assert_eq!(editor.cursor(), 7);
        editor.move_home();
        editor.move_home();
        assert_eq!(editor.cursor(), 4);
    }

    #[test]
    fn utf8_accents_move_and_delete_one_character_at_a_time() {
        let mut editor = TextEditor::with_text("café");
        assert_eq!(editor.cursor(), 4);
        editor.backspace();
        assert_eq!(editor.text(), "caf");
        assert_eq!(editor.cursor(), 3);

        editor.insert_str("ñ");
        editor.insert_str("é");
        assert_eq!(editor.text(), "cafñé");
        assert_eq!(editor.cursor(), 5);
        editor.move_left();
        assert_eq!(editor.cursor(), 4);
        assert_eq!(editor.text(), "cafñé");
        editor.delete();
        assert_eq!(editor.text(), "cafñ");
        assert_eq!(editor.cursor(), 4);
        assert_eq!(editor.cursor_byte(), 5);
    }

    #[test]
    fn accents_count_as_single_columns_across_lines() {
        let mut editor = TextEditor::with_text("ñé\nok");
        assert_eq!(editor.line_column(), (1, 2));
        editor.move_up();
        assert_eq!(editor.line_column(), (0, 2));
        editor.move_home();
        assert_eq!(editor.cursor(), 0);
        editor.insert_str("á");
        assert_eq!(editor.text(), "áñé\nok");
    }

    #[test]
    fn line_start_bytes_mark_where_each_logical_line_begins() {
        // S13: the view shapes the text and reports a byte index inside one
        // logical line; these are the offsets it adds to reach the text.
        assert_eq!(
            TextEditor::with_text("uno\ndos").line_start_bytes(),
            vec![0, 4]
        );
        assert_eq!(TextEditor::with_text("a\n").line_start_bytes(), vec![0, 2]);
        assert_eq!(
            TextEditor::with_text("ñ\nb\nc").line_start_bytes(),
            vec![0, 3, 5]
        );
        assert_eq!(TextEditor::new().line_start_bytes(), vec![0]);
    }

    #[test]
    fn a_byte_index_from_the_text_layout_moves_the_cursor() {
        // S13: a click lands on a glyph, so it reports a byte index, while the
        // editor counts characters.
        let mut editor = TextEditor::with_text("café");
        editor.set_cursor_byte(3);
        assert_eq!(editor.cursor(), 3);
        editor.set_cursor_byte(4);
        assert_eq!(
            editor.cursor(),
            3,
            "a byte inside é floors to the character"
        );
        editor.set_cursor_byte(5);
        assert_eq!(editor.cursor(), 4);
        editor.set_cursor_byte(99);
        assert_eq!(editor.cursor(), 4, "past the end it stays at the end");
        editor.set_cursor_byte(0);
        editor.insert_str("x");
        assert_eq!(editor.text(), "xcafé");
    }

    #[test]
    fn set_cursor_clamps_and_set_text_moves_to_the_end() {
        let mut editor = TextEditor::new();
        editor.set_cursor(99);
        assert_eq!(editor.cursor(), 0);
        editor.set_text("nuevo");
        assert_eq!(editor.cursor(), 5);
        assert!(!editor.is_empty());
    }
}
