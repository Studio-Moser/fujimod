//! The native session behind the emulator UI.
//!
//! A camera is served in a share [`Room`]: every controller, the desktop
//! window included, joins it over WebRTC, sends commands on a data channel
//! and receives the LCD as video. Guest execution stays on the host's session
//! thread; a [`Viewer`] applies the controllers' input to any [`Run`] between
//! guest slices.

pub mod launch;
mod protocol;
mod server;
mod usb;

pub use server::{Endpoint, Room, Run, Viewer, serve};

use fujimod_emulator_boot::xp5::RunHost;

impl Run for RunHost {
    fn session(&self) -> &fujimod_emulator_session::Session {
        RunHost::session(self)
    }
    fn session_mut(&mut self) -> &mut fujimod_emulator_session::Session {
        RunHost::session_mut(self)
    }
    fn ticks_per_second(&self) -> u64 {
        RunHost::ticks_per_second(self)
    }
    fn step(&mut self) -> Result<(), String> {
        RunHost::step(self).map(drop)
    }
    fn settle(&mut self) -> Result<(), String> {
        RunHost::step(self).map(drop)
    }
    fn frames(
        &mut self,
    ) -> Result<Vec<fujimod_emulator_devices::graphics::scanout::Frame>, String> {
        Ok(self.take_frames())
    }
    fn finish(self) -> Result<serde_json::Value, String> {
        RunHost::finish(self, Ok(()))
    }
}

/// Shortest wall time between LCD reads, about 30 images a second.
const FRAME_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

/// Shortest guest time a window click holds a firmware key, and the shortest
/// gap before the next press of it. A desktop click can reach the board as a
/// press and release in neighboring slices, and a firmware key scan drops
/// presses shorter than a few scans (the X-T20's drops 20 ms and takes 40),
/// so the window spaces each control's key edges at least this far apart.
const MIN_KEY_EDGE: std::time::Duration = std::time::Duration::from_millis(100);

/// An opened camera of any processor, run live for its window.
pub struct Live {
    camera: fujimod_emulator_boot::Camera,
    selection: fujimod_catalog::reference::ResolvedSelection,
    read_at: std::time::Instant,
    /// Firmware patches applied at their guest times, counted from the open.
    patches: fujimod_emulator_boot::patch::Schedule,
    start: u64,
    /// The guest tick of the next patch, where a run stops so it lands on time.
    next_patch: Option<u64>,
    /// Controls pressed through a firmware key wire, not a contact circuit.
    keyed: std::collections::BTreeSet<String>,
    /// Firmware key edges in guest-tick order: when, which control, pressed.
    edges: std::collections::VecDeque<(u64, String, bool)>,
    /// The tick and direction of each control's last scheduled key edge.
    last_edge: std::collections::BTreeMap<String, (u64, bool)>,
}

impl Live {
    pub fn new(
        camera: fujimod_emulator_boot::Camera,
        selection: fujimod_catalog::reference::ResolvedSelection,
    ) -> Self {
        let start = camera.session.board.now();
        Self {
            camera,
            selection,
            read_at: std::time::Instant::now() - FRAME_INTERVAL,
            patches: Default::default(),
            start,
            next_patch: None,
            keyed: Default::default(),
            edges: Default::default(),
            last_edge: Default::default(),
        }
    }

    /// Apply `patches` at their guest times, counted from now; patches due
    /// at once are applied before the guest runs again.
    pub fn with_patches(
        mut self,
        patches: fujimod_emulator_boot::patch::Schedule,
    ) -> Result<Self, String> {
        self.patches = patches;
        self.start = self.camera.session.board.now();
        self.patch()?;
        Ok(self)
    }

    fn patch(&mut self) -> Result<(), String> {
        let board = &self.camera.session.board;
        self.next_patch =
            self.patches
                .advance(board, board.now(), self.start, self.camera.ticks_per_second)?;
        Ok(())
    }

    /// Run the guest for up to `slice` ticks, stopping at a queued key edge
    /// or the next patch, then send the edges and apply the patches that are due.
    fn run(&mut self, slice: u64) -> Result<(), String> {
        let session = &mut self.camera.session;
        let now = session.board.now();
        let next_edge = self.edges.front().map(|(at, ..)| *at);
        let until = run_until(now, slice, [next_edge, self.next_patch]);
        session.run_window(u64::MAX, self.camera.quantum, None, Some(until))?;
        self.apply_edges()?;
        self.patch()
    }

    fn apply_edges(&mut self) -> Result<(), String> {
        let now = self.camera.session.board.now();
        while self.edges.front().is_some_and(|(at, ..)| *at <= now) {
            let (_, id, pressed) = self.edges.pop_front().unwrap();
            if let Some(wire) = firmware_key(&self.selection, &id) {
                fujimod_emulator_boot::application::key_input(
                    &mut self.camera.session,
                    &wire,
                    pressed,
                )?;
            }
        }
        Ok(())
    }
}

/// The application-profile key wiring a physical control presses, as its
/// catalog behavior names the firmware key; `None` when the catalog names
/// none or the key has no declared wiring.
pub fn firmware_key(
    selection: &fujimod_catalog::reference::ResolvedSelection,
    id: &str,
) -> Option<fujimod_emulator_boot::application::KeyWire> {
    let name = selection
        .physical_controls
        .as_ref()?
        .pointer(&format!("/controls/{id}/behavior/press/name"))?
        .as_str()?;
    fujimod_emulator_boot::application::KeyWire::resolve(selection, name).ok()
}

/// Queue a control's key edge at `now`, or `spacing` ticks after its last
/// edge when that is later. A repeated edge, such as a release with no press,
/// is dropped.
fn schedule_key_edge(
    edges: &mut std::collections::VecDeque<(u64, String, bool)>,
    last_edge: &mut std::collections::BTreeMap<String, (u64, bool)>,
    id: &str,
    pressed: bool,
    now: u64,
    spacing: u64,
) {
    let at = match last_edge.get(id) {
        Some((_, last)) if *last == pressed => return,
        None if !pressed => return,
        Some((tick, _)) => now.max(tick + spacing),
        None => now,
    };
    last_edge.insert(id.to_owned(), (at, pressed));
    // Each control's edges are already in order; keep the queue sorted across controls.
    let index = edges.partition_point(|(tick, ..)| *tick <= at);
    edges.insert(index, (at, id.to_owned(), pressed));
}

/// The tick a run from `now` stops at: `slice` ticks on, or the earliest
/// future stop (a key edge or a patch) before that.
fn run_until(now: u64, slice: u64, stops: [Option<u64>; 2]) -> u64 {
    stops
        .into_iter()
        .flatten()
        .filter(|at| *at > now)
        .fold(now + slice.max(1), u64::min)
}

impl Run for Live {
    fn session(&self) -> &fujimod_emulator_session::Session {
        &self.camera.session
    }
    fn session_mut(&mut self) -> &mut fujimod_emulator_session::Session {
        &mut self.camera.session
    }
    fn ticks_per_second(&self) -> u64 {
        self.camera.ticks_per_second
    }
    fn step(&mut self) -> Result<(), String> {
        // About one LCD frame of guest time per slice keeps the window responsive.
        self.run(self.camera.ticks_per_second / 60)
    }
    fn settle(&mut self) -> Result<(), String> {
        self.run(self.camera.ticks_per_second / 1000)
    }
    fn frames(
        &mut self,
    ) -> Result<Vec<fujimod_emulator_devices::graphics::scanout::Frame>, String> {
        if self.read_at.elapsed() < FRAME_INTERVAL {
            return Ok(Vec::new());
        }
        self.read_at = std::time::Instant::now();
        // The wiring is located once the firmware has loaded its configuration.
        if self.camera.session.controls.is_none() {
            let _ = fujimod_emulator_controls::connect(
                &mut self.camera.session,
                &self.selection,
                self.camera.ticks_per_second,
            );
        }
        fujimod_emulator_boot::lcd_frames(&mut self.camera.session)
    }
    /// A control the session's contact circuits cannot drive, such as an
    /// X-T20 button on a resistor ladder, is pressed through the firmware key
    /// its catalog behavior names, as timed `--actions` presses are, with its
    /// edges spaced [`MIN_KEY_EDGE`] apart.
    fn contact_input(
        &mut self,
        id: &str,
        stage: Option<&str>,
        release: bool,
    ) -> Result<(), String> {
        if !self.keyed.contains(id) {
            let contact = self.camera.session.contact_input(id, stage, release);
            if contact.is_ok() || release || firmware_key(&self.selection, id).is_none() {
                return contact;
            }
            self.keyed.insert(id.to_owned());
        }
        let now = self.camera.session.board.now();
        let spacing = (MIN_KEY_EDGE.as_nanos() * u128::from(self.camera.ticks_per_second)
            / 1_000_000_000) as u64;
        schedule_key_edge(
            &mut self.edges,
            &mut self.last_edge,
            id,
            !release,
            now,
            spacing,
        );
        self.apply_edges()
    }
    fn finish(self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({
            "guest_ticks": self.camera.session.board.now(),
            "instructions": self.camera.session.board.instruction_counts(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{firmware_key, run_until, schedule_key_edge};
    use std::collections::{BTreeMap, VecDeque};

    #[test]
    fn the_xt20_window_presses_its_rear_buttons_through_the_key_ladder() {
        let selection = fujimod_catalog::reference::ReferenceCatalog::bundled()
            .unwrap()
            .resolve_firmware("xt20-211")
            .unwrap();
        for id in [
            "menu_ok_button",
            "disp_back_button",
            "quick_menu_button",
            "selector_up_button",
            "selector_down_button",
            "selector_left_button",
            "selector_right_button",
        ] {
            assert!(
                matches!(
                    firmware_key(&selection, id),
                    Some(fujimod_emulator_boot::application::KeyWire::Analog(_))
                ),
                "{id}"
            );
        }
        // A control whose catalog behavior names no firmware key.
        assert!(firmware_key(&selection, "lens_release_button").is_none());
    }

    #[test]
    fn window_clicks_hold_each_key_and_space_its_presses() {
        let (mut edges, mut last) = (VecDeque::new(), BTreeMap::new());
        let mut click = |id: &str, pressed: bool, now: u64| {
            schedule_key_edge(&mut edges, &mut last, id, pressed, now, 100);
        };
        // A quick double click on RIGHT and a press of UP in between.
        click("right", true, 0);
        click("right", false, 10);
        click("up", true, 20);
        click("right", true, 30);
        click("right", false, 40);
        click("up", false, 400);
        // A release with no press changes nothing.
        click("left", false, 50);
        let got: Vec<_> = edges
            .iter()
            .map(|(at, id, pressed)| (*at, id.as_str(), *pressed))
            .collect();
        assert_eq!(
            got,
            [
                (0, "right", true),
                (20, "up", true),
                (100, "right", false),
                (200, "right", true),
                (300, "right", false),
                (400, "up", false),
            ]
        );
    }

    #[test]
    fn a_run_stops_at_the_next_key_edge_or_patch() {
        // A frame slice of 100 ticks from tick 1000.
        assert_eq!(run_until(1000, 100, [None, None]), 1100);
        // A patch due within the slice lands on its tick, before a later key edge.
        assert_eq!(run_until(1000, 100, [Some(1080), Some(1005)]), 1005);
        assert_eq!(run_until(1000, 100, [Some(1020), Some(1050)]), 1020);
        // Stops past the slice, or already reached, leave the slice as it is.
        assert_eq!(run_until(1000, 100, [Some(1000), Some(5000)]), 1100);
        // A zero slice still advances one tick.
        assert_eq!(run_until(1000, 0, [None, None]), 1001);
    }
}
