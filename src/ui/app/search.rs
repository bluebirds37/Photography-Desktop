use super::*;
use std::ops::Range;

fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        if units + c.len_utf16() > utf16 {
            return index;
        }
        units += c.len_utf16();
    }
    text.len()
}
fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].encode_utf16().count()
}

impl TimelapseApp {
    fn search_range_from_utf16(&self, range: Range<usize>) -> Range<usize> {
        let start = byte_offset(&self.image_search, range.start);
        let end = byte_offset(&self.image_search, range.end).max(start);
        start..end
    }
    fn search_range_to_utf16(&self, range: Range<usize>) -> Range<usize> {
        utf16_offset(&self.image_search, range.start)..utf16_offset(&self.image_search, range.end)
    }
    fn replace_search(&mut self, range: Range<usize>, text: &str) -> Range<usize> {
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        self.image_search.replace_range(range.clone(), &clean);
        let end = range.start + clean.len();
        self.search_selection = end..end;
        range.start..end
    }
    pub(super) fn search_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        let handled = key.key == "escape"
            || (key.modifiers.control && matches!(key.key.as_str(), "a" | "v"))
            || matches!(
                key.key.as_str(),
                "backspace" | "delete" | "left" | "right" | "home" | "end"
            );
        if key.key == "escape" {
            self.search_marked = None;
            self.focus_workspace(window);
        } else if key.modifiers.control && key.key == "a" {
            self.search_selection = 0..self.image_search.len();
        } else if key.modifiers.control && key.key == "v" {
            if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let range = self.search_selection.clone();
                self.replace_search(range, &value);
            }
        } else if key.key == "backspace" || key.key == "delete" {
            let mut range = self.search_selection.clone();
            if range.is_empty() {
                if key.key == "backspace" {
                    range.start = self.image_search[..range.start]
                        .char_indices()
                        .last()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                } else {
                    range.end += self.image_search[range.end..]
                        .chars()
                        .next()
                        .map(char::len_utf8)
                        .unwrap_or(0);
                }
            }
            self.replace_search(range, "");
            self.search_marked = None;
        } else if matches!(key.key.as_str(), "left" | "right" | "home" | "end") {
            let range = self.search_selection.clone();
            let pos = match key.key.as_str() {
                "home" => 0,
                "end" => self.image_search.len(),
                "left" if !range.is_empty() => range.start,
                "right" if !range.is_empty() => range.end,
                "left" => self.image_search[..range.start]
                    .char_indices()
                    .last()
                    .map(|(i, _)| i)
                    .unwrap_or(0),
                _ => {
                    range.end
                        + self.image_search[range.end..]
                            .chars()
                            .next()
                            .map(char::len_utf8)
                            .unwrap_or(0)
                }
            };
            self.search_selection = pos..pos;
        }
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }
}

impl EntityInputHandler for TimelapseApp {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.search_range_from_utf16(range);
        *actual = Some(self.search_range_to_utf16(range.clone()));
        Some(self.image_search[range].to_string())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.search_range_to_utf16(self.search_selection.clone()),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.search_marked
            .clone()
            .map(|r| self.search_range_to_utf16(r))
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.search_marked = None;
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|r| self.search_range_from_utf16(r))
            .or(self.search_marked.clone())
            .unwrap_or(self.search_selection.clone());
        self.replace_search(range, text);
        self.search_marked = None;
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|r| self.search_range_from_utf16(r))
            .or(self.search_marked.clone())
            .unwrap_or(self.search_selection.clone());
        let inserted = self.replace_search(range, text);
        self.search_marked = if inserted.is_empty() {
            None
        } else {
            Some(inserted.clone())
        };
        if let Some(selected) = selected {
            let segment = &self.image_search[inserted.clone()];
            let start = inserted.start + byte_offset(segment, selected.start);
            let end =
                inserted.start + byte_offset(segment, selected.end).max(start - inserted.start);
            self.search_selection = start..end;
        }
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.image_search.encode_utf16().count())
    }
}

#[cfg(test)]
mod tests {
    use super::{byte_offset, utf16_offset};

    #[test]
    fn search_offsets_handle_chinese_and_supplementary_characters() {
        let text = "夜景🌆01";
        assert_eq!(byte_offset(text, 0), 0);
        assert_eq!(&text[..byte_offset(text, 2)], "夜景");
        assert_eq!(&text[..byte_offset(text, 4)], "夜景🌆");
        assert_eq!(utf16_offset(text, "夜景🌆".len()), 4);
    }
}
