//! Sharing a trip by link: the choices as they stand, or once planned the
//! plan with its way to go chosen, as `#trip?…` (`trip::TripForm::share`),
//! copied and put in the address bar; and a page opened with one planning
//! it again.

use web_sys::Element;

use crate::trip::{self, TripForm};

use super::App;
use super::dom::copy_to_clipboard;

impl App {
    /// The trip's link, on the clipboard (`button` shows it's copied) and
    /// in the address bar, for where the clipboard isn't allowed.
    pub(super) fn share_trip(&mut self, button: &Element) {
        let way = self.is_planned().then_some(self.trip_chosen);
        let fragment = self.trip_form.share(way);
        let Some(window) = web_sys::window() else {
            return;
        };
        let href = window.location().href().unwrap_or_default();
        let page = href.split('#').next().unwrap_or_default();
        let link = format!("{page}#{fragment}");
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&link));
        }
        copy_to_clipboard(&link, button);
    }

    /// The page opened with a shared trip's link (`#trip?…`): planning it,
    /// its choices made, and if it was planned, planned again with the same
    /// way to go chosen. Says whether there was one.
    pub(super) fn open_shared(&mut self) -> bool {
        let hash = (web_sys::window()).and_then(|w| w.location().hash().ok());
        let Some((form, way)) = hash.as_deref().and_then(trip::shared) else {
            return false;
        };
        self.open_trip(form, way);
        true
    }

    fn open_trip(&mut self, form: TripForm, way: Option<usize>) {
        self.trip_form = form;
        self.set_planning(true);
        if let Some(way) = way {
            self.trip_field("plan", "");
            self.trip_chosen = way;
            self.show_selection_info();
        }
    }
}
