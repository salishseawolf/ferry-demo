//! Sharing a trip by link: the choices as they stand, or once planned the
//! plan with its way to go chosen, as `#trip?…` (`trip::TripForm::share`),
//! copied and put in the address bar; and a page opened with one planning
//! it again.

use web_sys::Element;

use crate::trip::{self, Shared, TripForm};

use super::App;
use super::dom::copy_to_clipboard;

impl App {
    /// The trip's link, on the clipboard (`button` shows it's copied) and
    /// in the address bar, for where the clipboard isn't allowed.
    pub(super) fn share_trip(&mut self, button: &Element) {
        if let Some(link) = self.note_trip_link() {
            copy_to_clipboard(&link, button);
        }
    }

    /// The trip's link (the choices, and once planned the plan, with its
    /// way to go if one was chosen rather than chosen at first) put in the
    /// address bar, the page as it is: done as a plan is asked for or a way
    /// chosen, so the address is always the trip shown. Says what it put
    /// there.
    pub(super) fn note_trip_link(&self) -> Option<String> {
        let shared = match (self.is_planned(), self.trip_way_kept) {
            (false, _) => Shared::Choices,
            (true, false) => Shared::Plan,
            (true, true) => Shared::Way(self.trip_chosen),
        };
        let fragment = self.trip_form.share(shared);
        let window = web_sys::window()?;
        let href = window.location().href().ok()?;
        let page = href.split('#').next().unwrap_or_default();
        let link = format!("{page}#{fragment}");
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&link));
        }
        Some(link)
    }

    /// The page opened with a shared trip's link (`#trip?…`): planning it,
    /// its choices made, and if it was planned, planned again, with the
    /// same way to go chosen if one was. Says whether there was one.
    pub(super) fn open_shared(&mut self) -> bool {
        let hash = (web_sys::window()).and_then(|w| w.location().hash().ok());
        let Some((form, shared)) = hash.as_deref().and_then(trip::shared) else {
            return false;
        };
        self.open_trip(form, shared);
        true
    }

    fn open_trip(&mut self, form: TripForm, shared: Shared) {
        self.trip_form = form;
        self.set_planning(true);
        match shared {
            Shared::Choices => {}
            Shared::Plan => self.trip_field("plan", ""),
            Shared::Way(way) => {
                self.trip_field("plan", "");
                self.trip_chosen = way;
                self.trip_way_kept = true;
                self.note_trip_link();
                self.show_selection_info();
            }
        }
    }
}
