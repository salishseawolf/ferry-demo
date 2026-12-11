//! The app in the browser: the map, its ferries and the panels over
//! it, drawn each frame by `App`. Without a GPU to draw the map, the
//! panels work all the same, with a list of the boats in its place
//! (`no_map`).

mod airport;
mod bake;
mod debug;
mod dom;
mod ferries;
mod fetches;
mod fireworks;
mod fit;
mod gestures;
mod hex;
mod labels;
mod map;
mod measuring;
mod modes;
mod no_map;
mod notes;
mod picking;
mod setup;
mod sharing;
mod sheet;
mod terminal_fields;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{Element, HtmlCanvasElement, KeyboardEvent, WheelEvent};

use crate::camera::MapCamera;
use crate::finder::{self, DayChoice, Finder, Scope, Sheet, Target};
use crate::fleet::{Fleet, Vessel, dimensions_from, vessels_from};
use crate::geo::{EARTH_RADIUS_M, LonLat};
use crate::grid::{KITSAP_SLICE, h3_cell};
use crate::hexgrid::boundary;
use crate::legend;
use crate::live::{Feed, Update, VESSELS_MS};
use crate::measure::Measure;
use crate::palette;
use crate::renderer::{Globals, pixel_ratio};
use crate::routes::{self, Leg, ServiceRoute};
use crate::scene::{HOVER_CELL_COLOR, Scene, Segment};
use crate::terminals::{Terminals, bulletins_from, sailings_from};
use crate::terrain::MapView;
use crate::tiles::TerrainLoader;
use crate::trip::{self, TripForm};
use crate::view::{LAYER_CELLS, LAYER_FERRIES, LAYER_ROADS, STYLE_CARTOGRAPHIC, STYLE_HYPSOMETRIC};
use ferry_model::api::{
    AdviceCheck, LiveNotices, LiveSailings, LiveVessels, Network, Plan, RouteSailings,
    RouteSchedule, SEATAC, SEATAC_NAME, Vessels,
};
use glam::DVec3;

use debug::Perf;
use dom::{clock, date_clock, now_ms, page_hidden, request_frame, show_error, trip_date};
use fetches::{Fetches, FinderDocs};
use fit::Flight;
use gestures::{Glide, Press};
use hex::HexGrid;
use labels::Labels;
use map::Map;
use measuring::MeasureBox;
use no_map::NoMap;
use notes::{Notes, html_escape};
use picking::RouteLine;
use setup::run;
use sheet::SheetDrag;

/// Older sailings to a page.
const OLDER_PAGE: u32 = 40;
const LINE_WIDTH_CSS_PX: f64 = 2.0;
/// Layer tray checkboxes and the layer bit each controls.
const LAYER_TOGGLES: [(&str, u32); 3] = [
    ("layer-ferries", LAYER_FERRIES),
    ("layer-roads", LAYER_ROADS),
    ("layer-cells", LAYER_CELLS),
];
/// The map style choices, by their radio buttons' `value` in index.html.
const STYLE_CHOICES: [(&str, u32); 2] = [
    ("cartographic", STYLE_CARTOGRAPHIC),
    ("hypsometric", STYLE_HYPSOMETRIC),
];
/// Terrain relief is drawn at this vertical exaggeration.
const RELIEF: f64 = 2.0;
/// How often the performance panel refreshes (ms); updating the page every
/// frame would itself cost time.
const PERF_REFRESH_MS: f64 = 250.0;
/// The map counts as idle after this long (ms) without a redraw.
const IDLE_AFTER_MS: f64 = 500.0;
/// After the tab becomes visible, wait this long (ms) before creating the
/// GPU device (a page reloaded in the background) or drawing again. The
/// browser is rebuilding canvases then (the old page's, our own), and
/// Firefox crashed when our swapchain was created in the same moment.
const TAB_RETURN_GRACE_MS: f64 = 300.0;
/// An outline is at most this share of the hull's beam.
const VESSEL_LINE_OF_BEAM: f64 = 0.3;
const VESSEL_HOVER_LINE_PX: f64 = 2.5;
/// Names show when the map is at least this detailed (ground meters per
/// CSS px), `LABEL_GAP_PX` from their symbol's box (placement.rs picks
/// the side and slot).
const LABEL_MAX_M_PER_PX: f64 = 150.0;
const LABEL_GAP_PX: f64 = 6.0;
/// Terminal anchors: their height on the ground (m), to scale with the
/// terrain like the hulls at full size (shrinking as the view zooms in:
/// terminals::symbol_scale), and how far inland of the slip they stand:
/// `ANCHOR_INLAND` anchor heights, plus `ANCHOR_CLEAR_M` on the ground to
/// clear the boats at the dock (up to about 140 m long) when the anchor
/// is small. Names show from a wider view than
/// boats', and a hovered terminal lists this many upcoming sailings.
const ANCHOR_M: f64 = 720.0;
const ANCHOR_INLAND: f64 = 0.9;
const ANCHOR_CLEAR_M: f64 = 150.0;
/// An anchor with its gauge spans half its height either side, and from
/// 0.535 of its height above its center to 0.92 below (markers.wgsl): a box
/// this many heights across and tall either side of a center this far
/// below the anchor's.
const ANCHOR_HALF_WIDTH: f64 = 0.5;
const ANCHOR_HALF_HEIGHT: f64 = 0.73;
const ANCHOR_DROP: f64 = 0.19;
const TERMINAL_LABEL_MAX_M_PER_PX: f64 = 300.0;
const TERMINAL_SAILINGS_SHOWN: usize = 4;
/// Notice dots (#notes) show when the map is at least this detailed
/// (ground meters per CSS px), overlapping their symbol like a badge, on
/// the side of it with the most room (placement::place_badges): at a
/// terminal's anchor, by a corner (above it raised by `NOTE_RAISE` of
/// their size) or a side; at a boat, either side of the hull
/// `BOAT_NOTE_REACH` of the way from its middle to each end, or just past
/// an end, however it's turned. Like the symbols they're to scale with the
/// terrain: a terminal's `NOTE_M` across on the ground, a boat's
/// `BOAT_NOTE_SHARE` of its length. A note's panel opens away from the window's edge it
/// would run past: leftward within `NOTE_FLIP_PX` of the right, upward in
/// the lower part of the window.
const NOTE_MAX_M_PER_PX: f64 = TERMINAL_LABEL_MAX_M_PER_PX;
const NOTE_M: f64 = 360.0;
const BOAT_NOTE_SHARE: f64 = 0.3;
const BOAT_NOTE_REACH: f64 = 0.7;
const NOTE_RAISE: f64 = 0.3;
const NOTE_FLIP_PX: f64 = 330.0;
const NOTE_UP_FRACTION: f64 = 0.55;
/// Clicking something highlighted flies the view, over `FLIGHT_MS`, to
/// fit everything highlighted in `FIT_SHARE` of the canvas's width or
/// height, whichever binds. Each symbol counts with its size on the
/// ground; the fit settles within `FIT_ITERATIONS` refinements.
const FLIGHT_MS: f64 = 700.0;
const FIT_SHARE: f64 = 0.9;
const FIT_ITERATIONS: usize = 12;
/// How soon to ask again for a plan the server's still loading for.
const NOT_READY_RETRY_MS: f64 = 3_000.0;
/// Ferry routes: faint dashed ink, `ROUTE_DASH_PX` CSS px per dash and gap.
const ROUTE_ALPHA: f32 = 0.45;
const ROUTE_WIDTH: f32 = 0.75;
const ROUTE_DASH_PX: f32 = 7.0;
/// Highlighting a route or a boat: the cursor picks a route's leg near
/// its line (web/gestures.rs), and the whole route lights up. Highlighted routes glow (two soft passes
/// of the hover color, in standard line widths) under darker dashes, and
/// highlighted boats and terminals get a halo. Hovering a route dims what
/// isn't on it to `DIM_ALPHA`.
const ROUTE_GLOW: [(f32, f32); 2] = [(5.0, 0.18), (2.5, 0.35)];
/// On a route of several legs, the leg under the cursor glows brighter.
const LEG_GLOW: (f32, f32) = (3.5, 0.3);
const ROUTE_HIGHLIGHT_ALPHA: f32 = 0.85;
/// The roads of drives between terminals: faint and fine, under the
/// routes, so the ferries lead; and stronger as lit for a trip's drives.
const ROAD_ALPHA: f32 = 0.35;
const ROAD_WIDTH: f32 = 0.75;
const ROAD_HIGHLIGHT_ALPHA: f32 = 1.0;
const ROAD_HIGHLIGHT_WIDTH: f32 = 1.25;
const SYMBOL_GLOW_ALPHA: f32 = 0.7;
const DIM_ALPHA: f32 = 0.8;
/// The sun, fixed over the slice: from the northwest, 45° up, the usual
/// light for hillshaded relief (slopes facing it read as raised).
const SUN_AZIMUTH_DEG: f64 = 315.0;
const SUN_ELEVATION_DEG: f64 = 45.0;
type FrameCallback = Rc<RefCell<Option<Closure<dyn FnMut(f64)>>>>;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    let _ = console_log::init_with_level(log::Level::Info);
    wasm_bindgen_futures::spawn_local(async {
        if let Err(e) = run().await {
            log::error!("{e}");
            show_error(&e);
        }
    });
}

/// The page of a leg's older sailings being looked at, over the details of
/// what's selected.
struct OlderView {
    target: Target,
    route: usize,
    terminal: u32,
    before_ms: i64,
    title: String,
    /// How many pages have been asked for.
    pages: usize,
}

/// A route's schedule for a day picked, over the details of what's
/// selected.
struct DayView {
    target: Target,
    choice: DayChoice,
}

struct App {
    canvas: HtmlCanvasElement,
    /// None when the browser can't draw the map, or stopped being able
    /// to: `no_map` shows instead.
    renderer: Option<Map>,
    /// Why the GPU was lost, once it is (set from the device's callback).
    map_lost: modes::Lost,
    /// The lines of each overlay (`renderer::OVERLAYS`) as last set, for a
    /// renderer started later (`modes::switch`).
    overlays: Vec<(u32, Vec<Segment>)>,
    /// Mode switches begun (`modes::switch`), so only the latest lands.
    switches: u32,
    no_map: NoMap,
    camera: MapCamera,
    measure: Measure,
    /// Last on-planet cursor position while measuring, so the box keeps
    /// the live reading when the cursor leaves to click the copy button.
    measure_end: Option<LonLat>,
    measure_box: MeasureBox,
    /// Whether the measuring tool is on: clicks then set points to
    /// measure between, rather than fly to what's highlighted.
    measuring: bool,
    hex: HexGrid,
    /// Visible `LAYER_*` bits, mirroring the tray checkboxes.
    layers: u32,
    /// `STYLE_*`, mirroring the "Style" dropdown.
    style: u32,
    /// Cursor in CSS pixels relative to the canvas, if over it.
    cursor: Option<(f64, f64)>,
    press: Option<Press>,
    /// The pointer last used on the map is a finger, which gets more
    /// room to tap and pick (web/gestures.rs).
    touch: bool,
    /// A tap on nothing not long ago (CSS px, ms): another soon there
    /// zooms in.
    empty_tap: Option<((f64, f64), f64)>,
    /// A phone's details sheet being dragged by its handle, and whether
    /// the last press on the handle dragged it, which makes no tap
    /// (web/sheet.rs).
    sheet_drag: Option<SheetDrag>,
    sheet_dragged: bool,
    legend: Element,
    /// The map settings (#settings), with the key, and its button.
    settings: Element,
    settings_toggle: Element,
    perf: Perf,
    terrain: TerrainLoader,
    /// No drawing before this time (ms; see `TAB_RETURN_GRACE_MS`).
    resume_at_ms: f64,
    /// Something changed since the last frame (input, settings): the map
    /// is only redrawn then, or while tiles load or the canvas resizes.
    redraw: bool,
    /// When the map was last drawn (animation frame time, ms), and whether
    /// that's long enough ago to count as idle (`IDLE_AFTER_MS`).
    last_draw_ms: f64,
    idle: bool,
    /// The server's documents (see `live`).
    network_feed: Feed<Network>,
    vessel_info_feed: Feed<Vessels>,
    vessel_feed: Feed<LiveVessels>,
    sailings_feed: Feed<LiveSailings>,
    notices_feed: Feed<LiveNotices>,
    /// The latest live documents, kept to read again as names arrive, and
    /// the boats' names (from their details).
    live_vessels: Option<LiveVessels>,
    live_sailings: Option<LiveSailings>,
    vessel_names: HashMap<u32, String>,
    /// The data credits (#credits): the terrain's, then the network's.
    credits: Element,
    credits_base: String,
    /// What the finder's details show, and the older sailings being
    /// looked through.
    docs: FinderDocs,
    older_sailings: Fetches<RouteSailings>,
    older: Option<OlderView>,
    /// The schedule for a day picked ("route id|date"), and the page
    /// showing it.
    day_schedules: Fetches<RouteSchedule>,
    day: Option<DayView>,
    /// A trip's choices, which of its ways to go is chosen (lit on the
    /// map), and the plans fetched, by address.
    trip_form: TripForm,
    trip_chosen: usize,
    plans: Fetches<Plan>,
    /// Whether the finder is planning a trip rather than searching.
    planning: bool,
    /// The plan (by address) the Plan button last asked for: shown while
    /// the choices are still those.
    planned: Option<String>,
    /// The plan (by address) the map last flew to the way to go of: one
    /// arriving for other choices is flown to once.
    trip_flown: Option<String>,
    /// Whether a way to go was chosen, by hand or by a shared link (which
    /// then keeps it), rather than the first, as at first.
    trip_way_kept: bool,
    /// How arrival advice has held (the debug panel).
    advice_check: Fetches<AdviceCheck>,
    /// The fleet's last report, and a line on how current it is.
    fleet: Fleet,
    terminals: Terminals,
    fleet_status: String,
    labels: Labels,
    /// Each notice dot's slot last frame, which it keeps while it can.
    dot_slots: HashMap<String, usize>,
    notes: Notes,
    /// SeaTac's icon over the map (web/airport.rs).
    airport_icon: Element,
    /// The route network from the server: each leg's line as drawn, the
    /// legs between terminals, and the routes riders know (with their ids,
    /// alongside), which group the legs.
    routes: Vec<RouteLine>,
    legs: Vec<Leg>,
    /// The roads of the planner's drives (unit vectors), and those each
    /// pair of ends (lower id first) takes, by index.
    roads: Vec<Vec<DVec3>>,
    drive_roads: HashMap<(u32, u32), Vec<usize>>,
    /// Points around everything highlighted (unit vectors), which a click
    /// flies to; empty when nothing is. And the flight under way, if any.
    focus_points: Vec<DVec3>,
    /// What the pointer's on, as the finder knows it: a click brings it
    /// up there.
    pointed: Option<Target>,
    /// A click on the map not yet acted on: where (CSS px), and whether
    /// by touch. The next frame finds what's there (as it does for the
    /// pointer) and acts on it; a touch has no pointer to find it by.
    pending_click: Option<((f64, f64), bool)>,
    flight: Option<Flight>,
    /// The map gliding on after a swipe (web/gestures.rs).
    glide: Option<Glide>,
    /// The finder at the top, and whether the data behind its selection's
    /// details has changed since they were shown.
    finder: Finder,
    finder_stale: bool,
    service_routes: Vec<ServiceRoute>,
    /// When moving boats next need a redraw (animation frame time, ms),
    /// and how long after a frame that is, as the last frame found.
    vessels_due_ms: f64,
    vessels_step_ms: f64,
    hud_vessel: Element,
    /// Baking the basemap (`?bake`): nothing but the terrain is drawn.
    bake: Option<bake::Bake>,
}

impl App {
    /// The point on the slice under the cursor, if any.
    fn hover(&self) -> Option<LonLat> {
        self.surface_at(self.cursor?)
            .filter(|&p| KITSAP_SLICE.contains(p))
            .map(LonLat::from_vec)
    }

    /// Normalized device coordinates for a position in CSS pixels.
    fn ndc(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let (w, h) = (
            self.canvas.client_width() as f64,
            self.canvas.client_height() as f64,
        );
        (2.0 * x / w - 1.0, 1.0 - 2.0 * y / h)
    }

    /// Unit vector of the surface point under a CSS-pixel position, on or
    /// off the slice (drags can grab the planet beyond its edge).
    fn surface_at(&self, pos: (f64, f64)) -> Option<DVec3> {
        let (x, y) = self.ndc(pos);
        self.camera.surface_at(x, y)
    }

    fn set_style(&mut self, style: u32) {
        self.redraw = true;
        self.style = style;
        self.update_legend();
    }

    /// Redraw the color key for the current style and overlays.
    fn update_legend(&self) {
        self.legend.set_inner_html(&legend::html(
            self.style,
            self.layers,
            self.hex.resolution,
            RELIEF,
            &self.fleet_status,
        ));
    }

    fn set_layer(&mut self, bit: u32, on: bool) {
        self.redraw = true;
        if on {
            self.layers |= bit;
        } else {
            self.layers &= !bit;
        }
        self.update_legend();
    }

    /// One animation frame; `time_ms` is the frame's timestamp.
    fn frame(&mut self, time_ms: f64) {
        let start = now_ms();
        let lost = self.map_lost.lock().ok().and_then(|mut m| m.take());
        if let Some(message) = lost
            && self.renderer.is_some()
        {
            log::error!("{message}");
            self.lose_map(
                "The map stopped: the browser lost its GPU. Reload the page to try again.",
            );
        }
        if let Some(flight) = &mut self.flight {
            let started = *flight.started_ms.get_or_insert(time_ms);
            let t = ((time_ms - started) / FLIGHT_MS).clamp(0.0, 1.0);
            let pose = flight.at(t);
            if t >= 1.0 {
                self.flight = None;
            }
            self.set_pose(pose);
            self.redraw = true;
        }
        self.glide_on(time_ms);
        if self.planning {
            fireworks::draw(time_ms);
        }
        let paused = page_hidden() || start < self.resume_at_ms;
        if self.layers & LAYER_FERRIES != 0 && !paused {
            self.network_feed.poll(time_ms);
            self.vessel_info_feed.poll(time_ms);
            self.vessel_feed.poll(time_ms);
            self.sailings_feed.poll(time_ms);
            self.notices_feed.poll(time_ms);
        }
        if let Some(Ok(network)) = self.network_feed.take() {
            self.receive_network(&network);
        }
        if let Some(Ok(info)) = self.vessel_info_feed.take() {
            self.fleet.dimensions = dimensions_from(&info);
            self.vessel_names = info.vessels.into_iter().map(|v| (v.id, v.name)).collect();
            self.read_live();
        }
        if let Some(update) = self.vessel_feed.take() {
            self.receive_vessels(update);
        }
        if let Some(Ok(sailings)) = self.sailings_feed.take() {
            self.live_sailings = Some(sailings);
            self.read_live();
        }
        if let Some(Ok(notices)) = self.notices_feed.take() {
            self.terminals.set_bulletins(bulletins_from(&notices));
            self.finder_stale = true;
            self.redraw = true;
        }
        self.receive_fetches();
        if let Some(i) = self.finder.rested(now_ms())
            && self.finder.select(i)
        {
            self.selection_changed();
        }
        if self.finder_stale {
            self.finder_stale = false;
            self.show_selection_info();
            if self.renderer.is_none() {
                self.no_map.show_list(&self.fleet, &self.service_routes);
            }
        }
        let vessels_due = self.layers & LAYER_FERRIES != 0 && time_ms >= self.vessels_due_ms;
        let wanted = self.redraw
            || vessels_due
            || self.terrain.busy()
            || self.renderer.as_ref().is_some_and(Map::needs_frame);
        if !paused && wanted && self.renderer.is_some() {
            // After an idle spell, average afresh: the gap isn't a slow
            // frame. Short gaps (between mouse events) are just activity.
            if time_ms - self.last_draw_ms > IDLE_AFTER_MS {
                self.perf.stats.pause();
            }
            self.redraw = false;
            self.draw_frame();
            if let Some(bake) = &mut self.bake {
                bake.ready = !self.terrain.busy();
            }
            self.perf.stats.record(time_ms, now_ms() - start);
            self.last_draw_ms = time_ms;
            self.vessels_due_ms = time_ms + self.vessels_step_ms;
        }
        self.idle = time_ms - self.last_draw_ms > IDLE_AFTER_MS;
        if self.perf.visible && time_ms - self.perf.shown_at >= PERF_REFRESH_MS {
            self.perf.shown_at = time_ms;
            self.update_perf_panel();
        }
    }

    /// Takes in the route network: the terminals, the legs and their
    /// lines (drawn as a static overlay), the routes riders know, and the
    /// network's credits.
    fn receive_network(&mut self, network: &Network) {
        self.terminals.set_network(network);
        let names = self.terminals.names();
        let name = |id: u32| names.get(&id).cloned().unwrap_or_else(|| id.to_string());
        let mut scene = Scene::default();
        let ink = palette::linear_rgba(palette::VESSEL_INK, ROUTE_ALPHA);
        self.routes = network
            .legs
            .iter()
            .map(|leg| {
                let route = routes::Route {
                    way: leg.id,
                    name: String::new(),
                    curves: leg.curves.clone(),
                };
                let path = route.path();
                let points: Vec<DVec3> = path.iter().map(|p| p.to_unit()).collect();
                scene.add_dashed_line(&points, EARTH_RADIUS_M, ink, ROUTE_WIDTH, ROUTE_DASH_PX);
                RouteLine {
                    name: leg.ends.map_or_else(
                        || format!("Way {}", leg.id),
                        |[a, b]| format!("{} ↔ {}", name(a), name(b)),
                    ),
                    points,
                }
            })
            .collect();
        self.set_overlay(LAYER_FERRIES, scene.segments);
        let mut roads = Scene::default();
        let ink = palette::linear_rgba(palette::ROAD, ROAD_ALPHA);
        self.roads = (network.roads.iter())
            .map(|road| {
                let points: Vec<DVec3> = (road.points.iter())
                    .map(|&[lon, lat]| LonLat::new(lon, lat).to_unit())
                    .collect();
                roads.add_line(&points, EARTH_RADIUS_M, ink, ROAD_WIDTH);
                points
            })
            .collect();
        self.set_overlay(LAYER_ROADS, roads.segments);
        self.drive_roads = (network.drives.iter())
            .map(|d| {
                let [a, b] = d.ends;
                let roads = d.roads.iter().map(|&r| r as usize).collect();
                ((a.min(b), a.max(b)), roads)
            })
            .collect();
        self.legs = network
            .legs
            .iter()
            .map(|l| Leg {
                ends: l.ends.map(|[a, b]| (a, b)),
                length_m: l.length_m,
            })
            .collect();
        let index: HashMap<u64, usize> = network
            .legs
            .iter()
            .enumerate()
            .map(|(i, l)| (l.id, i))
            .collect();
        self.service_routes = network
            .routes
            .iter()
            .map(|r| ServiceRoute {
                name: r.name.clone(),
                legs: r
                    .legs
                    .iter()
                    .filter_map(|id| index.get(id).copied())
                    .collect(),
                terminals: r.terminals.iter().copied().collect(),
            })
            .collect();
        self.docs.route_ids = network.routes.iter().map(|r| r.id.clone()).collect();
        // The ferry routes' credit, and the planner's drives'.
        let credits = network.attribution.join(" · ");
        self.credits.set_inner_html(&format!(
            "{} · {}",
            self.credits_base,
            html_escape(&credits)
        ));
        log::info!(
            "route network: {} terminals, {} legs, {} routes",
            self.terminals.list.len(),
            self.legs.len(),
            self.service_routes.len()
        );
        self.read_live();
        // A trip opened before the terminals came (a shared link): named
        // now, its choices too.
        if self.planning {
            self.show_trip();
            self.show_selection_info();
        }
    }

    /// Reads the live documents again into boats and sailings, with the
    /// names known now.
    fn read_live(&mut self) {
        let names = self.terminals.names();
        if let Some(doc) = &self.live_vessels {
            self.fleet.vessels = vessels_from(doc, &self.vessel_names, &names);
        }
        if let Some(doc) = &self.live_sailings {
            self.terminals
                .set_space(sailings_from(doc, &self.vessel_names, &names));
        }
        self.finder_stale = true;
        self.redraw = true;
    }

    /// Asks the server when to arrive by car at terminal `id`.
    fn want_advice(&mut self, id: u32) {
        let url = format!("api/v1/advice?terminal={id}");
        self.docs.advice.want(&id.to_string(), url);
    }

    /// Asks the server for route `r`'s crossing times and schedule, and
    /// its terminals' arrival advice.
    fn want_route(&mut self, r: usize) {
        let terminals: Vec<u32> = (self.service_routes.get(r))
            .map(|route| route.terminals.iter().copied().collect())
            .unwrap_or_default();
        for &t in &terminals {
            self.want_advice(t);
        }
        let Some(id) = self.docs.route_ids.get(r) else {
            return;
        };
        for &t in &terminals {
            let url = format!("api/v1/sailings?route={id}&terminal={t}");
            self.docs.sailings.want(&format!("{id}|{t}"), url);
        }
        let url = format!("api/v1/stats/crossings?route={id}");
        self.docs.crossings.want(id, url);
        self.docs
            .schedules
            .want(id, format!("api/v1/schedule?route={id}"));
        self.docs
            .route_loads
            .want(id, format!("api/v1/stats/loads?route={id}"));
    }

    fn receive_fetches(&mut self) {
        let fresh = [
            self.docs.receive(),
            self.older_sailings.receive("older sailings"),
            self.day_schedules.receive("day's schedule"),
            self.plans.receive("trip plan"),
        ];
        if self.advice_check.receive("advice check") && self.perf.visible {
            self.update_perf_panel();
        }
        if fresh.contains(&true) {
            self.finder_stale = true;
        }
        // A plan the server is still loading the schedules for: asked
        // again every few seconds while it's the one shown.
        if self.planning
            && self.is_planned()
            && let Some(url) = self.planned.clone()
        {
            self.plans
                .retry_not_ready(&url, url.clone(), NOT_READY_RETRY_MS);
        }
        // A trip's plan, newly here: fly to its way to go, once the
        // network's here to place it (a page opened with a shared link may
        // have the plan first).
        if self.planning
            && !self.legs.is_empty()
            && self.trip_plan().is_some()
            && let Some(url) = self.planned.clone()
            && self.trip_flown.as_ref() != Some(&url)
        {
            self.trip_flown = Some(url);
            let lit = self.highlight_target(Target::Trip);
            let points = self.points_around(&lit, js_sys::Date::now());
            self.fly_to(&points);
            self.redraw = true;
        }
    }

    /// Takes in the latest boats: new positions, or why there are none.
    fn receive_vessels(&mut self, update: Update<LiveVessels>) {
        self.finder_stale = true;
        let as_of = |vessels: &[Vessel]| {
            let newest = vessels.iter().map(|v| v.reported_ms).fold(0.0, f64::max);
            clock(newest)
        };
        self.fleet_status = match update {
            Ok(doc) => {
                let source = doc.source.clone();
                self.live_vessels = Some(doc);
                self.read_live();
                let vessels = &self.fleet.vessels;
                let in_service = vessels.iter().filter(|v| v.in_service).count();
                let moving = vessels.iter().filter(|v| v.is_moving()).count();
                let mut status = format!(
                    "{in_service} boats in service, {moving} under way, as of {}. \
                     Updated every {:.0} s.",
                    as_of(vessels),
                    VESSELS_MS / 1000.0
                );
                if source.stale {
                    status += &format!(
                        " WSF hasn't answered since {}.",
                        clock(source.fetched_ms as f64)
                    );
                }
                status
            }
            Err(e) if self.fleet.vessels.is_empty() => {
                format!("Ferry positions unavailable ({e}).")
            }
            Err(e) => format!(
                "Couldn't refresh ({e}); positions as of {}.",
                as_of(&self.fleet.vessels)
            ),
        };
        self.redraw = true;
        self.update_legend();
    }

    /// The finder's query changed: lists the best matches, the best
    /// selected.
    fn search(&mut self) {
        let query = self.finder.input.value();
        let all = finder::entries(&self.fleet, &self.terminals, &self.service_routes);
        let found = finder::matches(&query, &all);
        let before = self.finder.entry().map(|e| e.target);
        self.finder.show(found);
        if self.finder.entry().map(|e| e.target) != before {
            self.selection_changed();
        } else {
            self.show_selection_info();
        }
    }

    /// Brings `target` up in the finder, as if searched for by name: its
    /// name in the search field, the best matches with it first, and its
    /// details open (half a phone's screen; the keyboard stays down).
    fn find(&mut self, target: Target) {
        // Planning, a terminal picked fills where from or where to while
        // they're open; anything else goes back to searching.
        if self.planning {
            if let Target::Terminal(id) = target
                && self.trip_form.pick(id)
            {
                self.trip_changed();
                return;
            }
            self.set_planning(false);
        }
        let all = finder::entries(&self.fleet, &self.terminals, &self.service_routes);
        let Some(entry) = all.iter().find(|e| e.target == target).cloned() else {
            return;
        };
        self.finder.input.set_value(&entry.name);
        let mut found = finder::matches(&entry.name, &all);
        found.retain(|e| e.target != target);
        found.insert(0, entry);
        found.truncate(finder::SHOWN);
        self.finder.show(found);
        self.finder.set_sheet(Sheet::Half);
        self.set_settings_open(false);
        self.show_selection_info();
    }

    /// Keys in the finder: Tab and the arrow keys move the selection,
    /// Enter puts the list away, Escape clears the search.
    fn search_key(&mut self, e: &KeyboardEvent) {
        let step = match (e.key().as_str(), e.shift_key()) {
            ("Tab", false) | ("ArrowDown", _) => 1,
            ("Tab", true) | ("ArrowUp", _) => -1,
            ("Enter", _) => {
                self.finder.set_open(false);
                self.finder.set_sheet(Sheet::Half);
                return;
            }
            ("Escape", _) => {
                self.finder.input.set_value("");
                self.search();
                let _ = self.finder.input.blur();
                return;
            }
            _ => return,
        };
        // Tab cycles while there are matches; otherwise it moves focus on.
        if self.finder.entries.is_empty() {
            return;
        }
        e.prevent_default();
        self.finder.set_open(true);
        if self.finder.cycle(step) {
            self.selection_changed();
        }
    }

    /// A new selection: shows its details and flies to it.
    fn selection_changed(&mut self) {
        self.redraw = true;
        self.trip_chosen = 0;
        self.trip_flown = None;
        self.show_selection_info();
        let Some(target) = self.finder.entry().map(|e| e.target) else {
            return;
        };
        let lit = self.highlight_target(target);
        let points = self.points_around(&lit, js_sys::Date::now());
        self.fly_to(&points);
    }

    fn show_selection_info(&mut self) {
        let Some(target) = self.finder.entry().map(|e| e.target) else {
            return;
        };
        match target {
            Target::Route(r) => self.want_route(r),
            // A terminal's schedule is its routes'.
            Target::Terminal(id) => {
                self.want_advice(id);
                let serving: Vec<usize> = (self.service_routes.iter().enumerate())
                    .filter(|(_, r)| r.terminals.contains(&id))
                    .map(|(i, _)| i)
                    .collect();
                for r in serving {
                    self.want_route(r);
                }
            }
            Target::Vessel(id) => {
                let url = format!("api/v1/loads?vessel={id}");
                self.docs.vessel_loads.want(&id.to_string(), url);
            }
            // Planned only once the Plan button asks, for the choices then.
            Target::Trip => {
                if let Some(url) = self.planned.clone().filter(|_| self.is_planned()) {
                    self.plans.want(&url, url.clone());
                }
            }
        }
        self.want_older(target);
        self.want_day(target);
        let scope = Scope {
            fleet: &self.fleet,
            terminals: &self.terminals,
            routes: &self.service_routes,
            legs: &self.legs,
            fetched: &self.docs,
            now_ms: js_sys::Date::now(),
            clock: &clock,
            date_clock: &date_clock,
        };
        let mut info = scope.info(target);
        if target == Target::Trip {
            let name = |id: u32| self.terminal_name(id);
            let plan = (self.planned.as_ref())
                .filter(|_| self.is_planned())
                .map(|url| self.plans.loaded(url));
            let terminals = self.trip_terminals();
            // "Dec 10, 3:50 PM" up to its time.
            let day = |ms: f64| {
                let when = date_clock(ms);
                when.split(", ").next().unwrap_or_default().to_string()
            };
            let words = trip::Words {
                name: &name,
                clock: &clock,
                day: &day,
            };
            let known = trip::Known {
                terminals,
                today: Some(trip_date()),
                // The last day published, as the last plan had it.
                published_thru: (self.planned.as_ref())
                    .and_then(|url| self.plans.get(url))
                    .and_then(|p| p.published_thru.clone()),
                why_missing: (self.planned.as_ref())
                    .and_then(|url| self.plans.error(url))
                    .map(str::to_string),
            };
            let chosen = self.trip_chosen;
            info.plan = Some(trip::view(&self.trip_form, known, chosen, plan, &words));
        }
        let older = self.older.as_ref().map(|view| {
            let (pages, loading) = self.older_pages(view);
            scope.older_page(view.title.clone(), &pages, loading)
        });
        let page = older.or_else(|| {
            let view = self.day.as_ref()?;
            let key = self.day_key(&view.choice)?;
            Some(scope.day_page(view.choice.clone(), self.day_schedules.loaded(&key)))
        });
        self.finder.set_info(info);
        self.finder.set_page(page);
    }

    /// What a day's schedule is fetched as: "route id|date".
    fn day_key(&self, choice: &DayChoice) -> Option<String> {
        let id = self.docs.route_ids.get(choice.route)?;
        Some(format!("{id}|{}", choice.date.as_deref()?))
    }

    /// Asks for the schedule the day's page needs; it closes if the
    /// selection has moved on.
    fn want_day(&mut self, target: Target) {
        if self.day.as_ref().is_some_and(|v| v.target != target) {
            self.day = None;
        }
        let Some(view) = &self.day else { return };
        let (Some(key), Some(date)) = (self.day_key(&view.choice), view.choice.date.as_ref())
        else {
            return;
        };
        let id = key.split('|').next().unwrap_or_default();
        let url = format!("api/v1/schedule?route={id}&date={date}");
        self.day_schedules.want(&key, url);
    }

    /// Opens (or turns to) the page of a route's schedule for the day just
    /// picked in a date field; a day outside those published is ignored.
    fn open_day(&mut self, input: &web_sys::HtmlInputElement) {
        let date = input.value();
        let attr = |name: &str| input.get_attribute(name).unwrap_or_default();
        let (first, last) = (attr("data-day-first"), attr("data-day-last"));
        let (Ok(route), Some(target)) = (
            attr("data-day-route").parse::<usize>(),
            self.finder.entry().map(|e| e.target),
        ) else {
            return;
        };
        if date.is_empty() || date < first || date > last {
            return;
        }
        self.older = None;
        self.day = Some(DayView {
            target,
            choice: DayChoice {
                route,
                date: Some(date),
                first,
                last,
            },
        });
        self.show_selection_info();
    }

    /// `view`'s pages in hand, and whether more are on their way.
    fn older_pages(&self, view: &OlderView) -> (Vec<&RouteSailings>, bool) {
        let mut pages = Vec::new();
        let mut before = view.before_ms;
        for _ in 0..view.pages {
            let Some(id) = self.docs.route_ids.get(view.route) else {
                break;
            };
            let key = format!("{id}|{}|{before}", view.terminal);
            let Some(page) = self.older_sailings.get(&key) else {
                return (pages, true);
            };
            pages.push(page);
            match page.sailings.last() {
                Some(last) if page.more => before = last.departs_ms,
                _ => break,
            }
        }
        (pages, false)
    }

    /// Asks for what the page of older sailings needs; it closes if the
    /// selection has moved on.
    fn want_older(&mut self, target: Target) {
        if self.older.as_ref().is_some_and(|v| v.target != target) {
            self.older = None;
        }
        let Some(view) = &self.older else { return };
        let Some(id) = self.docs.route_ids.get(view.route).cloned() else {
            return;
        };
        let (route_terminal, pages) = (format!("{id}|{}", view.terminal), view.pages);
        let terminal = view.terminal;
        let mut before = view.before_ms;
        for _ in 0..pages {
            let key = format!("{route_terminal}|{before}");
            let url = format!(
                "api/v1/sailings?route={id}&terminal={terminal}&before_ms={before}&limit={OLDER_PAGE}"
            );
            self.older_sailings.want(&key, url);
            match self.older_sailings.get(&key) {
                Some(page) if page.more => match page.sailings.last() {
                    Some(last) => before = last.departs_ms,
                    None => break,
                },
                _ => break,
            }
        }
    }

    /// Opens the page of older sailings a "See older" button leads to.
    fn open_older(&mut self, button: &Element) {
        let number = |name: &str| {
            button
                .get_attribute(name)
                .and_then(|v| v.parse::<i64>().ok())
        };
        let (Some(route), Some(terminal), Some(before_ms), Some(target)) = (
            number("data-older-route"),
            number("data-older-terminal"),
            number("data-older-before"),
            self.finder.entry().map(|e| e.target),
        ) else {
            return;
        };
        self.older = Some(OlderView {
            target,
            route: route as usize,
            terminal: terminal as u32,
            before_ms,
            title: button.get_attribute("data-older-title").unwrap_or_default(),
            pages: 1,
        });
        self.show_selection_info();
    }

    fn terminal_name(&self, id: u32) -> String {
        if id == SEATAC {
            return SEATAC_NAME.to_string();
        }
        let t = self.terminals.list.iter().find(|t| t.id == id);
        t.map_or_else(|| format!("Terminal {id}"), |t| t.name.clone())
    }

    /// The plan fetched for the trip as its choices stand.
    fn trip_plan(&self) -> Option<&Plan> {
        self.plans
            .get(self.planned.as_ref().filter(|_| self.is_planned())?)
    }

    /// Whether the Plan button has asked for the choices as they stand.
    fn is_planned(&self) -> bool {
        self.planned.is_some() && self.planned == self.trip_form.url()
    }

    /// Switches the finder between searching by name and planning a trip
    /// (the Search and Plan buttons): planning, the trip is its one match,
    /// its details open; searching, the matches for what's typed.
    fn set_planning(&mut self, planning: bool) {
        self.planning = planning;
        self.finder.set_planning(planning);
        self.older = None;
        self.day = None;
        if planning {
            self.show_trip();
            self.selection_changed();
            self.finder.set_open(true);
            self.finder.set_sheet(Sheet::Half);
        } else {
            self.search();
        }
        self.redraw = true;
    }

    /// Lists the trip being planned, under its title, its details open.
    fn show_trip(&mut self) {
        let name = |id: u32| self.terminal_name(id);
        let entry = finder::Entry {
            target: Target::Trip,
            name: self.trip_form.title(&name),
            kind: "Trip",
        };
        self.finder.show(vec![entry]);
    }

    /// One of a trip's choices changed in its details (`data-plan`), or a
    /// button there was pressed (`data-plan-action`).
    fn trip_field(&mut self, name: &str, value: &str) {
        if name == "plan" {
            // The Plan button: the ways to go for the choices as they
            // stand, asked again at once if the last asking failed.
            self.planned = self.trip_form.url();
            if let Some(url) = &self.planned {
                self.plans.forget_failed(url);
            }
            self.trip_chosen = 0;
            self.trip_flown = None;
            self.trip_way_kept = false;
            self.redraw = true;
            self.note_trip_link();
            self.show_selection_info();
        } else if self.trip_form.set(name, value) {
            self.trip_changed();
        }
    }

    /// The trip's choices changed: its title and details anew, and the
    /// first way to go chosen (still planned, ferries first changed, the
    /// ways may be listed anew: `trip::arranged`).
    fn trip_changed(&mut self) {
        self.trip_way_kept = false;
        self.trip_chosen = 0;
        self.redraw = true;
        if self.is_planned() {
            self.note_trip_link();
        }
        self.show_trip();
        self.show_selection_info();
    }

    /// A way to go chosen in a trip's details: lit on the map, and flown
    /// to.
    fn choose_trip(&mut self, i: usize) {
        self.trip_chosen = i;
        self.trip_way_kept = true;
        self.redraw = true;
        if self.is_planned() {
            self.note_trip_link();
        }
        self.show_selection_info();
        if let Some(target) = self.finder.entry().map(|e| e.target) {
            let lit = self.highlight_target(target);
            let points = self.points_around(&lit, js_sys::Date::now());
            self.fly_to(&points);
        }
    }

    /// Back from the page over the details to them.
    fn close_page(&mut self) {
        self.older = None;
        self.day = None;
        self.show_selection_info();
    }

    /// The next page of older sailings.
    fn more_older(&mut self) {
        if let Some(view) = &mut self.older {
            view.pages += 1;
        }
        self.show_selection_info();
    }

    fn draw_frame(&mut self) {
        let Some((width, height)) = self.renderer.as_mut().map(Map::sync_size) else {
            return;
        };
        self.camera.set_aspect(width as f64 / height as f64);
        let dpr = pixel_ratio();

        if let Some((at, _)) = self.pending_click {
            self.cursor = Some(at);
        }
        let hover = self.hover();
        let (_, m_per_px, _) = self.view_scale();
        let globals = Globals {
            view_proj: self.camera.view_proj().as_mat4().to_cols_array_2d(),
            light_dir: sun_direction().as_vec3().extend(0.0).to_array(),
            params: [
                width as f32,
                height as f32,
                self.camera.radius as f32,
                (LINE_WIDTH_CSS_PX * dpr) as f32,
            ],
            flags: [self.layers, 0, self.style, 0],
            slice: KITSAP_SLICE
                .center
                .to_unit()
                .as_vec3()
                .extend(KITSAP_SLICE.angle().cos() as f32)
                .to_array(),
            terrain: [RELIEF as f32, m_per_px as f32, 0.0, 0.0],
        };
        let marker_scale = self.camera.altitude.min(self.camera.radius);
        if !self.measure.is_finished() && hover.is_some() {
            self.measure_end = hover;
        }
        let mut scene = Scene::default();
        if self.bake.is_none() {
            scene = Scene::build(&self.measure, hover, self.camera.radius, marker_scale);
            self.add_ferries(&mut scene);
            self.update_hex_grid();
            if let Some(h) = hover.filter(|_| self.layers & LAYER_CELLS != 0) {
                let cell = h3_cell(h, self.hex.resolution);
                scene.add_outline(&boundary(cell), self.camera.radius, HOVER_CELL_COLOR);
            }
        }
        // Tile detail follows CSS pixels: finer on high-DPI screens would
        // quadruple the tiles for little visible gain.
        let height_px = self.canvas.client_height().max(1) as f64;
        let view = MapView::new(&self.camera, height_px);
        match &mut self.renderer {
            Some(Map::Gpu(renderer)) => {
                let regions = self.terrain.update(renderer, &view);
                renderer.render(&globals, &scene, &regions);
            }
            Some(Map::Flat(renderer)) => renderer.render(&self.camera, &globals, &scene),
            None => {}
        }
        self.update_measure_box();
        // A click: fly to what it was on, and bring that up in the finder.
        if let Some((at, touch)) = self.pending_click.take() {
            if touch {
                self.tapped(at, self.pointed.is_some());
            }
            // The finder first, so the fit leaves room for its details.
            if let Some(target) = self.pointed {
                self.find(target);
            }
            self.fly_to_focus();
            if touch {
                self.cursor = None;
            }
            self.redraw = true;
        }
    }

    /// Replaces the lines of the overlay drawn for `layer`.
    fn set_overlay(&mut self, layer: u32, segments: Vec<Segment>) {
        if let Some(renderer) = &mut self.renderer {
            renderer.set_overlay(layer, &segments);
        }
        self.overlays.retain(|(l, _)| *l != layer);
        self.overlays.push((layer, segments));
    }

    /// Gives a newly started renderer the overlays' lines.
    fn replay_overlays(&mut self) {
        if let Some(renderer) = &mut self.renderer {
            for (layer, segments) in &self.overlays {
                renderer.set_overlay(*layer, segments);
            }
        }
    }

    /// Gives up on the map, saying why: the list of boats takes its place,
    /// and what only the map used goes away with it (index.html hides the
    /// rest under `.no-map`).
    fn lose_map(&mut self, why: &str) {
        self.renderer = None;
        self.set_measuring(false);
        self.set_settings_open(false);
        self.notes.close();
        self.no_map.show(why);
        self.no_map.show_list(&self.fleet, &self.service_routes);
    }

    /// Opens or closes the map settings.
    fn set_settings_open(&self, open: bool) {
        let _ = self.settings.toggle_attribute_with_force("hidden", !open);
        let _ = self
            .settings_toggle
            .set_attribute("aria-expanded", if open { "true" } else { "false" });
    }

    fn key_down(&mut self, e: &KeyboardEvent) {
        self.redraw = true;
        // Leave browser shortcuts alone, and keys aimed at controls.
        let on_control = e
            .target()
            .and_then(|t| t.dyn_into::<Element>().ok())
            .is_some_and(|el| matches!(el.tag_name().as_str(), "INPUT" | "BUTTON"));
        if on_control || e.ctrl_key() || e.meta_key() || e.alt_key() || self.renderer.is_none() {
            return;
        }
        match e.key().as_str() {
            "Escape" if !self.settings.has_attribute("hidden") => {
                self.set_settings_open(false);
                e.prevent_default();
            }
            "Escape" if self.notes.close() => e.prevent_default(),
            "Escape" if self.measuring => {
                self.set_measuring(false);
                e.prevent_default();
            }
            "m" | "M" => {
                self.set_measuring(!self.measuring);
                e.prevent_default();
            }
            _ => {}
        }
    }

    fn wheel(&mut self, e: &WheelEvent) {
        self.redraw = true;
        self.flight = None;
        self.glide = None;
        e.prevent_default();
        // deltaMode 1 is lines; treat a line as about 16 px.
        let px = e.delta_y() * if e.delta_mode() == 1 { 16.0 } else { 1.0 };
        // About the cursor, which keeps the ground under it.
        let (x, y) = self.ndc((e.offset_x() as f64, e.offset_y() as f64));
        self.camera.zoom_at(px * 0.001, x, y);
    }
}

/// Drive `frame` from requestAnimationFrame. The closure re-schedules itself.
/// Toward the sun (unit vector), from the slice center's horizon.
fn sun_direction() -> DVec3 {
    let center = KITSAP_SLICE.center;
    let (east, north) = center.east_north();
    let (az, el) = (SUN_AZIMUTH_DEG.to_radians(), SUN_ELEVATION_DEG.to_radians());
    let horizontal = north * az.cos() + east * az.sin();
    (center.to_unit() * el.sin() + horizontal * el.cos()).normalize()
}

fn animate(app: Rc<RefCell<App>>) {
    let callback: FrameCallback = Rc::new(RefCell::new(None));
    let next = callback.clone();
    *callback.borrow_mut() = Some(Closure::new(move |time_ms: f64| {
        app.borrow_mut().frame(time_ms);
        request_frame(next.borrow().as_ref().unwrap());
    }));
    request_frame(callback.borrow().as_ref().unwrap());
}
