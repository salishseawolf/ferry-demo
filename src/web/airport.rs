//! SeaTac on the map (phase 8 of docs/trip-planner.md): an airplane icon
//! over the map (#airport in index.html), placed each frame as the notice
//! dots are, so it shows over either map, and named as terminals are.

use ferry_model::api::SEATAC_LON_LAT;
use glam::DVec3;

use super::App;
use crate::geo::LonLat;
use crate::placement::Rect;

/// The icon's size beside a terminal's anchor.
const AIRPORT_SCALE: f64 = 1.0;

/// Where SeaTac is, as a unit vector.
pub(super) fn airport_unit() -> DVec3 {
    let (lon, lat) = SEATAC_LON_LAT;
    LonLat { lon, lat }.to_unit()
}

impl App {
    /// Shows SeaTac's icon, an anchor's size (`anchor_px` CSS px), when
    /// it's on screen (`view`, CSS px), faded or lit with the terminals;
    /// says where it is, for naming it and keeping other names off it.
    /// None hides it.
    pub(super) fn place_airport(
        &self,
        anchor_px: Option<f64>,
        view: (f64, f64),
        faded: bool,
        lit: bool,
    ) -> Option<Rect> {
        let size = anchor_px.map(|px| px * AIRPORT_SCALE);
        let at = size.and_then(|size| {
            let (x, y) = self.screen_px(airport_unit())?;
            let inside = (-size..view.0 + size).contains(&x) && (-size..view.1 + size).contains(&y);
            inside.then_some((x, y, size))
        });
        let icon = &self.airport_icon;
        let Some((x, y, size)) = at else {
            let _ = icon.set_attribute("hidden", "");
            return None;
        };
        let mut class = String::from("airport");
        if faded {
            class += " dim";
        }
        if lit {
            class += " lit";
        }
        icon.set_class_name(&class);
        let _ = icon.set_attribute(
            "style",
            &format!("transform: translate({x:.1}px, {y:.1}px); --size: {size:.2}px"),
        );
        let _ = icon.remove_attribute("hidden");
        Some(Rect::around((x, y), (size / 2.0, size / 2.0)))
    }
}
