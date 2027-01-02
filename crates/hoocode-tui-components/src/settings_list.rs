//! Scrollable settings list with cycle-through values and submenus, ported
//! from `components/settings-list.ts`.
//!
//! Adaptation: the TypeScript `submenu` factory receives a `done` callback
//! closure that mutates the enclosing `SettingsList` when the submenu
//! finishes. Rust's borrow checker doesn't allow a closure to hold a
//! mutable reference back to its owner across calls, so the factory here
//! instead receives a shared `Rc<RefCell<Option<SubmenuOutcome>>>` "result
//! slot": the submenu component writes its outcome into the slot when
//! done, and `SettingsList` polls the slot after dispatching each input.

use hoocode_tui_keys::{first_key_name, KeybindingsManager, SPACE_KEY};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use hoocode_tui_fuzzy::fuzzy_filter;
use hoocode_tui_render::{Component, ComponentHandle};
use hoocode_tui_util::{
    apply_background_to_line, truncate_to_width, visible_width, wrap_text_with_ansi,
};

use crate::color::ColorFn;
use crate::input::Input;
use crate::picker_cursor::PickerCursor;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmenuOutcome {
    Selected(String),
    Cancelled,
}

pub type SubmenuFactory = Box<dyn Fn(&str, Rc<RefCell<Option<SubmenuOutcome>>>) -> ComponentHandle>;
pub type OnChangeFn = Box<dyn FnMut(&str, &str)>;

pub struct SettingItem {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub current_value: String,
    /// Display-only text after the value, dimmed and never cycled (a token
    /// price, a count).
    pub value_suffix: Option<String>,
    /// Extra text the search matches against, never rendered.
    pub keywords: Option<String>,
    /// If provided, Enter/Space cycles through these values.
    pub values: Option<Vec<String>>,
    /// If provided, Enter opens this submenu.
    pub submenu: Option<SubmenuFactory>,
    /// A row of a group, shown only while a search finds it: the search reads
    /// its `keywords`, not its label.
    pub found_only: bool,
}

/// The rows shown with no search.
fn unsearched(items: &[SettingItem]) -> Vec<usize> {
    (0..items.len()).filter(|&i| !items[i].found_only).collect()
}

pub type LabelValueFn = Box<dyn Fn(&str, bool) -> String>;

pub struct SettingsListTheme {
    pub label: LabelValueFn,
    pub value: LabelValueFn,
    pub description: ColorFn,
    pub cursor: String,
    pub hint: ColorFn,
    /// Background for the selected row, padded to the full width.
    pub selected_row: Option<ColorFn>,
}

#[derive(Default)]
pub struct SettingsListOptions {
    pub enable_search: bool,
}

pub struct SettingsList {
    items: Vec<SettingItem>,
    filtered_indices: Vec<usize>,
    theme: Rc<SettingsListTheme>,
    cursor: PickerCursor,
    pub on_change: Option<OnChangeFn>,
    pub on_cancel: Option<Box<dyn FnMut()>>,
    search_input: Option<Input>,
    search_enabled: bool,

    submenu_component: Option<ComponentHandle>,
    submenu_result_slot: Option<Rc<RefCell<Option<SubmenuOutcome>>>>,
    submenu_item_index: Option<usize>,
    /// The item (in `items`) whose submenu is open. `submenu_item_index` is
    /// the row in the displayed (possibly filtered) list, restored on close.
    submenu_item: Option<usize>,
}

impl SettingsList {
    pub fn new(
        items: Vec<SettingItem>,
        max_visible: usize,
        theme: SettingsListTheme,
        options: SettingsListOptions,
    ) -> Self {
        let filtered_indices = unsearched(&items);
        let search_enabled = options.enable_search;
        let theme = Rc::new(theme);
        let search_input = search_enabled.then(|| {
            let mut input = Input::new();
            // The query line's caret follows the list's own theme.
            let theme = theme.clone();
            input.prompt_color = Box::new(move |t: &str| (theme.hint)(t));
            input
        });
        Self {
            cursor: PickerCursor::new(filtered_indices.len(), max_visible),
            items,
            filtered_indices,
            theme,
            on_change: None,
            on_cancel: None,
            search_input,
            search_enabled,
            submenu_component: None,
            submenu_result_slot: None,
            submenu_item_index: None,
            submenu_item: None,
        }
    }

    /// Every item, in order (the TypeScript `items`).
    pub fn items(&self) -> &[SettingItem] {
        &self.items
    }

    /// The items the search currently shows (`filteredItems`).
    pub fn filtered_items(&self) -> Vec<&SettingItem> {
        self.filtered_indices
            .iter()
            .map(|&i| &self.items[i])
            .collect()
    }

    /// Whether the list takes a search query (`enableSearch`). A list without
    /// one has no filter row.
    pub fn search_enabled(&self) -> bool {
        self.search_enabled
    }

    /// The search query, for console rendering.
    pub fn query_text(&self) -> &str {
        self.search_input
            .as_ref()
            .map(|input| input.get_value())
            .unwrap_or("")
    }

    /// The selected row in the displayed list.
    pub fn selected(&self) -> usize {
        self.cursor.selected()
    }

    /// The cursor's window over the displayed list.
    pub fn window(&self) -> Range<usize> {
        self.cursor.window()
    }

    /// The scroll position, when the window is scrolled.
    pub fn scroll_footer(&self) -> Option<String> {
        self.cursor.footer()
    }

    /// Whether a submenu is open (a console renders through it).
    pub fn has_submenu(&self) -> bool {
        self.submenu_component.is_some()
    }

    /// The open submenu, if any (tests drive the submenu a row opened).
    pub fn open_submenu(&self) -> Option<ComponentHandle> {
        self.submenu_component.clone()
    }

    /// Fire the change callback as the list does when a row changes
    /// (`onChange(id, value)`).
    pub fn emit_change(&mut self, id: &str, value: &str) {
        if let Some(cb) = &mut self.on_change {
            cb(id, value);
        }
    }

    /// Fire the cancel callback (`onCancel()`).
    pub fn emit_cancel(&mut self) {
        if let Some(cb) = &mut self.on_cancel {
            cb();
        }
    }

    pub fn update_value(&mut self, id: &str, new_value: &str) {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.current_value = new_value.to_string();
        }
    }

    fn render_main_list(&mut self, width: u16) -> Vec<String> {
        let width_usize = width as usize;
        let mut lines = Vec::new();

        if self.search_enabled {
            if let Some(input) = &mut self.search_input {
                lines.extend(input.render(width));
            }
            lines.push(String::new());
        }

        if self.items.is_empty() {
            lines.push((self.theme.hint)("  No settings available"));
            if self.search_enabled {
                self.add_hint_line(&mut lines, width_usize);
            }
            return lines;
        }

        let display_indices: Vec<usize> = if self.search_enabled {
            self.filtered_indices.clone()
        } else {
            (0..self.items.len()).collect()
        };

        if display_indices.is_empty() {
            lines.push(truncate_to_width(
                &(self.theme.hint)("  No matching settings"),
                width_usize,
                "...",
                false,
            ));
            self.add_hint_line(&mut lines, width_usize);
            return lines;
        }

        let window = self.cursor.window();

        let max_label_width = self
            .items
            .iter()
            .map(|i| visible_width(&i.label))
            .max()
            .unwrap_or(0)
            .min(30);

        for (i, &item_idx) in display_indices
            .iter()
            .enumerate()
            .take(window.end)
            .skip(window.start)
        {
            let item = &self.items[item_idx];
            let is_selected = i == self.cursor.selected();
            // Unselected rows are indented by the cursor's width.
            let prefix_width = visible_width(&self.theme.cursor);
            let prefix = if is_selected {
                self.theme.cursor.clone()
            } else {
                " ".repeat(prefix_width)
            };

            let label_padded = format!(
                "{}{}",
                item.label,
                " ".repeat(max_label_width.saturating_sub(visible_width(&item.label)))
            );
            let label_text = (self.theme.label)(&label_padded, is_selected);

            let separator = "  ";
            let used_width = prefix_width + max_label_width + visible_width(separator);
            let value_max_width = width_usize.saturating_sub(used_width);

            let value_text = (self.theme.value)(
                &truncate_to_width(&item.current_value, value_max_width, "", false),
                is_selected,
            );
            // The suffix takes what the value left behind, so a narrow terminal
            // drops the price rather than the setting.
            let suffix_text = match item.value_suffix.as_deref().filter(|s| !s.is_empty()) {
                Some(suffix) => (self.theme.hint)(&truncate_to_width(
                    &format!("  {suffix}"),
                    value_max_width.saturating_sub(visible_width(&item.current_value)),
                    "",
                    false,
                )),
                None => String::new(),
            };

            let row = truncate_to_width(
                &format!("{prefix}{label_text}{separator}{value_text}{suffix_text}"),
                width_usize,
                "...",
                false,
            );
            lines.push(match (&self.theme.selected_row, is_selected) {
                (Some(band), true) => apply_background_to_line(&row, width_usize, |t| band(t)),
                _ => row,
            });
        }

        if let Some(footer) = self.cursor.footer() {
            let scroll_text = format!("  {footer}");
            lines.push((self.theme.hint)(&truncate_to_width(
                &scroll_text,
                width_usize.saturating_sub(2),
                "",
                false,
            )));
        }

        if let Some(&idx) = display_indices.get(self.cursor.selected()) {
            if let Some(desc) = &self.items[idx].description {
                lines.push(String::new());
                let wrapped = wrap_text_with_ansi(desc, width_usize.saturating_sub(2));
                for line in wrapped {
                    lines.push((self.theme.description)(&format!("  {line}")));
                }
            }
        }

        self.add_hint_line(&mut lines, width_usize);

        lines
    }

    fn add_hint_line(&self, lines: &mut Vec<String>, width: usize) {
        lines.push(String::new());
        let change = format!(
            "{}/{SPACE_KEY} to change",
            first_key_name("tui.select.confirm")
        );
        let cancel = format!("{} to cancel", first_key_name("tui.select.cancel"));
        let text = if self.search_enabled {
            format!("  Type to search · {change} · {cancel}")
        } else {
            format!("  {change} · {cancel}")
        };
        lines.push(truncate_to_width(
            &(self.theme.hint)(&text),
            width,
            "...",
            false,
        ));
    }

    pub fn handle_input_with(&mut self, data: &str, kb: &KeybindingsManager) {
        if let Some(submenu) = &self.submenu_component {
            submenu.borrow_mut().handle_input(data);
            self.check_submenu_result();
            return;
        }

        let display_indices: Vec<usize> = if self.search_enabled {
            self.filtered_indices.clone()
        } else {
            (0..self.items.len()).collect()
        };

        if self.cursor.handle_key(data, kb) {
            // Navigation: the cursor clamps at both ends.
        } else if kb.matches(data, "tui.select.confirm") || data == " " {
            self.activate_item(&display_indices);
        } else if kb.matches(data, "tui.select.cancel") {
            if let Some(cb) = &mut self.on_cancel {
                cb();
            }
        } else if self.search_enabled {
            let sanitized: String = data.chars().filter(|&c| c != ' ').collect();
            if sanitized.is_empty() {
                return;
            }
            if let Some(input) = &mut self.search_input {
                input.handle_input_with(&sanitized, kb);
                let query = input.get_value().to_string();
                self.apply_filter(&query);
            }
        }
    }

    fn check_submenu_result(&mut self) {
        let Some(slot) = &self.submenu_result_slot else {
            return;
        };
        let outcome = slot.borrow_mut().take();
        if let Some(outcome) = outcome {
            match outcome {
                SubmenuOutcome::Selected(value) => {
                    if let Some(idx) = self.submenu_item {
                        self.items[idx].current_value = value.clone();
                        let id = self.items[idx].id.clone();
                        if let Some(cb) = &mut self.on_change {
                            cb(&id, &value);
                        }
                    }
                }
                SubmenuOutcome::Cancelled => {}
            }
            self.close_submenu();
        }
    }

    fn open_item(&mut self, idx: usize) {
        let Some(factory) = self.items[idx].submenu.as_ref() else {
            return;
        };
        let slot = Rc::new(RefCell::new(None));
        let component = factory(&self.items[idx].current_value, slot.clone());
        self.submenu_item_index = Some(self.cursor.selected());
        self.submenu_item = Some(idx);
        self.submenu_result_slot = Some(slot);
        self.submenu_component = Some(component);
    }

    fn activate_item(&mut self, display_indices: &[usize]) {
        let Some(&idx) = display_indices.get(self.cursor.selected()) else {
            return;
        };

        if self.items[idx].submenu.is_some() {
            self.open_item(idx);
        } else if let Some(values) = &self.items[idx].values {
            if !values.is_empty() {
                let current_index = values
                    .iter()
                    .position(|v| v == &self.items[idx].current_value)
                    .unwrap_or(0);
                let next_index = (current_index + 1) % values.len();
                let new_value = values[next_index].clone();
                self.items[idx].current_value = new_value.clone();
                let id = self.items[idx].id.clone();
                if let Some(cb) = &mut self.on_change {
                    cb(&id, &new_value);
                }
            }
        }
    }

    fn close_submenu(&mut self) {
        self.submenu_component = None;
        self.submenu_result_slot = None;
        self.submenu_item = None;
        if let Some(idx) = self.submenu_item_index.take() {
            self.cursor.select(idx);
        }
    }

    /// Opens the submenu of the row `id`, shown or not. False when there is none.
    pub fn open(&mut self, id: &str) -> bool {
        let Some(index) = self.items.iter().position(|i| i.id == id) else {
            return false;
        };
        if self.items[index].submenu.is_none() {
            return false;
        }
        self.open_item(index);
        true
    }

    /// Filter the list by `query` (label plus keywords), as typing does: the
    /// rows that hold it, in order, or with none the closest ones.
    pub fn apply_filter(&mut self, query: &str) {
        if query.is_empty() {
            self.filtered_indices = unsearched(&self.items);
            self.cursor.reset(self.filtered_indices.len());
            return;
        }
        #[derive(Clone)]
        struct View {
            index: usize,
            label: String,
        }
        let views: Vec<View> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| View {
                index: i,
                label: match item.keywords.as_deref().filter(|k| !k.is_empty()) {
                    Some(keywords) if item.found_only => keywords.to_string(),
                    Some(keywords) => format!("{} {keywords}", item.label),
                    None => item.label.clone(),
                },
            })
            .collect();
        let wanted = query.to_lowercase();
        let mut filtered = views.clone();
        filtered.retain(|v| v.label.to_lowercase().contains(&wanted));
        if filtered.is_empty() {
            filtered = fuzzy_filter(&views, query, |v| v.label.clone());
        }
        // A group gives way to its own rows when the search found some of them.
        let shown: Vec<&SettingItem> = filtered.iter().map(|v| &self.items[v.index]).collect();
        let holds = |group: &SettingItem| {
            let inside = format!("{} › ", group.label);
            shown
                .iter()
                .any(|item| item.found_only && item.label.starts_with(&inside))
        };
        let kept: Vec<usize> = filtered
            .iter()
            .map(|v| v.index)
            .filter(|&i| self.items[i].found_only || !holds(&self.items[i]))
            .collect();
        self.filtered_indices = kept;
        self.cursor.reset(self.filtered_indices.len());
    }
}

impl Component for SettingsList {
    /// Keys go through the global keybindings (`getKeybindings()`).
    fn handle_input(&mut self, data: &str) {
        let kb = hoocode_tui_keys::get_keybindings();
        self.handle_input_with(data, &kb);
    }

    fn render(&mut self, width: u16) -> Vec<String> {
        if let Some(submenu) = &self.submenu_component {
            return submenu.borrow_mut().render(width);
        }
        self.render_main_list(width)
    }

    fn invalidate(&mut self) {
        if let Some(submenu) = &self.submenu_component {
            submenu.borrow_mut().invalidate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_tui_keys::default_tui_keybindings;
    use std::collections::HashMap;

    fn identity() -> ColorFn {
        Box::new(|s: &str| s.to_string())
    }

    fn theme() -> SettingsListTheme {
        SettingsListTheme {
            selected_row: None,
            label: Box::new(|s: &str, _sel| s.to_string()),
            value: Box::new(|s: &str, _sel| s.to_string()),
            description: identity(),
            cursor: "> ".to_string(),
            hint: identity(),
        }
    }

    fn kb() -> KeybindingsManager {
        KeybindingsManager::new(default_tui_keybindings(), HashMap::new())
    }

    fn item(id: &str, values: Vec<&str>) -> SettingItem {
        SettingItem {
            found_only: false,
            keywords: None,
            value_suffix: None,
            id: id.to_string(),
            label: id.to_string(),
            description: None,
            current_value: values[0].to_string(),
            values: Some(values.into_iter().map(String::from).collect()),
            submenu: None,
        }
    }

    #[test]
    fn renders_no_settings_message_when_empty() {
        let mut list = SettingsList::new(vec![], 5, theme(), SettingsListOptions::default());
        let lines = list.render(40);
        assert!(lines.iter().any(|l| l.contains("No settings available")));
    }

    #[test]
    fn renders_items_with_labels_and_values() {
        let mut list = SettingsList::new(
            vec![item("a", vec!["on", "off"])],
            5,
            theme(),
            SettingsListOptions::default(),
        );
        let lines = list.render(40);
        assert!(lines[0].contains('a'));
        assert!(lines[0].contains("on"));
    }

    #[test]
    fn space_cycles_through_values() {
        let mut list = SettingsList::new(
            vec![item("a", vec!["on", "off"])],
            5,
            theme(),
            SettingsListOptions::default(),
        );
        let changed = Rc::new(RefCell::new(None));
        let changed_clone = changed.clone();
        list.on_change = Some(Box::new(move |id, value| {
            *changed_clone.borrow_mut() = Some((id.to_string(), value.to_string()));
        }));
        list.handle_input_with(" ", &kb());
        assert_eq!(changed.borrow().as_ref().unwrap().1, "off");
    }

    #[test]
    fn cancel_calls_on_cancel() {
        let mut list = SettingsList::new(
            vec![item("a", vec!["on"])],
            5,
            theme(),
            SettingsListOptions::default(),
        );
        let cancelled = Rc::new(RefCell::new(false));
        let cancelled_clone = cancelled.clone();
        list.on_cancel = Some(Box::new(move || *cancelled_clone.borrow_mut() = true));
        list.handle_input_with("\x1b", &kb());
        assert!(*cancelled.borrow());
    }

    #[test]
    fn navigation_clamps_at_both_ends() {
        let mut list = SettingsList::new(
            vec![item("a", vec!["1"]), item("b", vec!["1"])],
            5,
            theme(),
            SettingsListOptions::default(),
        );
        list.handle_input_with("\x1b[A", &kb()); // up at the top stays put
        assert_eq!(list.cursor.selected(), 0);
        list.handle_input_with("\x1b[B", &kb());
        list.handle_input_with("\x1b[B", &kb()); // down at the bottom stays put
        assert_eq!(list.cursor.selected(), 1);
    }
}
