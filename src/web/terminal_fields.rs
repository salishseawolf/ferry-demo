//! Typing a terminal into a trip's From, To or stop field: suggestions by
//! the finder's fuzzy match as you type (`trip::suggest`), picked with the
//! arrow keys and Enter or a click; leaving the field mid-word puts back
//! what was chosen.

use web_sys::{HtmlInputElement, KeyboardEvent};

use crate::finder::{Sheet, hide_picks, show_picks, shown_picks};
use crate::trip;

use super::App;

impl App {
    /// The terminals to choose from, by name.
    pub(super) fn trip_terminals(&self) -> Vec<(u32, String)> {
        let mut terminals: Vec<(u32, String)> = (self.terminals.list.iter())
            .map(|t| (t.id, t.name.clone()))
            .collect();
        terminals.sort_by(|a, b| a.1.cmp(&b.1));
        terminals
    }

    /// A terminal field focused: its text selected, to type over, and
    /// every terminal offered. On a phone, the sheet makes room for the
    /// keyboard.
    pub(super) fn terminal_focused(&mut self, input: &HtmlInputElement) {
        input.select();
        // The click that focused it would undo the selection on its
        // mouseup: that's let off (see setup.rs).
        let _ = input.set_attribute("data-just-focused", "");
        let terminals = self.trip_terminals();
        show_picks(input, &trip::suggest("", &terminals), None);
        self.finder.set_sheet(Sheet::Full);
    }

    /// Typing in a terminal field: the best matches, the first marked to
    /// be picked by Enter.
    pub(super) fn terminal_typed(&mut self, input: &HtmlInputElement) {
        let _ = input.remove_attribute("data-just-focused");
        let terminals = self.trip_terminals();
        let typed = input.value();
        let found = trip::suggest(&typed, &terminals);
        let active = (!typed.trim().is_empty() && !found.is_empty()).then_some(0);
        show_picks(input, &found, active);
    }

    /// Keys in a terminal field: up and down move through the suggestions
    /// (opening them), Enter picks one, Escape puts back what was chosen.
    pub(super) fn terminal_key(&mut self, input: &HtmlInputElement, e: &KeyboardEvent) {
        let (ids, active) = shown_picks(input);
        match e.key().as_str() {
            key @ ("ArrowDown" | "ArrowUp") => {
                e.prevent_default();
                if ids.is_empty() {
                    self.terminal_typed(input);
                    return;
                }
                let last = ids.len() - 1;
                let next = match (key, active) {
                    ("ArrowDown", None) => 0,
                    ("ArrowDown", Some(i)) => (i + 1).min(last),
                    (_, None) | (_, Some(0)) => 0,
                    (_, Some(i)) => i - 1,
                };
                let terminals = self.trip_terminals();
                let shown: Vec<&(u32, String)> = (ids.iter())
                    .filter_map(|id| terminals.iter().find(|t| t.0 == *id))
                    .collect();
                show_picks(input, &shown, Some(next));
            }
            "Enter" => {
                e.prevent_default();
                let typed = trip::named(&input.value(), &self.trip_terminals());
                if let Some(id) = active.and_then(|i| ids.get(i).copied()).or(typed) {
                    self.terminal_picked(input, id);
                }
            }
            "Escape" if !ids.is_empty() => {
                e.prevent_default();
                e.stop_propagation();
                self.terminal_restored(input);
            }
            _ => {}
        }
    }

    /// Leaving a terminal field: a terminal named in full is taken, else
    /// what was chosen is put back.
    pub(super) fn terminal_left(&mut self, input: &HtmlInputElement) {
        match trip::named(&input.value(), &self.trip_terminals()) {
            Some(id) => self.terminal_picked(input, id),
            None => self.terminal_restored(input),
        }
    }

    /// Terminal `id` picked in a field: chosen, the trip's details anew.
    pub(super) fn terminal_picked(&mut self, input: &HtmlInputElement, id: u32) {
        hide_picks(input);
        input.set_value(self.terminal_name(id).trim());
        let name = input.get_attribute("data-pick").unwrap_or_default();
        self.trip_field(&name, &id.to_string());
    }

    /// The field's text back to the terminal chosen, its suggestions shut.
    fn terminal_restored(&mut self, input: &HtmlInputElement) {
        hide_picks(input);
        let name = input.get_attribute("data-pick").unwrap_or_default();
        let chosen = self.trip_form.terminal(&name);
        input.set_value(
            chosen
                .map_or(String::new(), |id| self.terminal_name(id))
                .trim(),
        );
    }
}
