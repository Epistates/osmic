//! The windowed application: wires input, tile loading, the cache, the
//! label overlay and the GPU renderer together.

use std::sync::Arc;
use std::time::{Duration, Instant};

use osmic_core::{Color, TileCoord};
use osmic_render::Camera;
use osmic_style::{EvalContext, LayerKind, Style};
use osmic_text::{LabelCandidate, TextEngine};
use tracing::{debug, info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::{WindowAttributes, WindowId};

use crate::controller::{Outcome, Scroll, ViewController};
use crate::gpu::{FrameOutcome, Gpu, region_scissor};
use crate::info::{self, InfoPanel};
use crate::loader::{LoadedTile, Poi, TileLoader};
use crate::overlay::{
    Layout, Motion, OverlayContent, OverlayInput, OverlayTracker, TileLabels, render_overlay,
};
use crate::plan::plan_draws;
use crate::renderer::{GpuTile, TileDraw, tile_draw_uniform};
use crate::tile_cache::{TileCache, Weigh};

/// Events sent to the event loop from other threads.
#[derive(Debug, Clone, Copy)]
pub enum UserEvent {
    /// A background worker finished a tile.
    TilesReady,
}

/// Tiles requested beyond the screen edge, in logical pixels, so panning
/// finds data already loaded.
const PREFETCH_MARGIN: f64 = 256.0;

/// Cache limits: tiles and bytes of mesh data.
const CACHE_ENTRIES: usize = 600;
const CACHE_BYTES: usize = 512 * 1024 * 1024;

/// A zoom gesture ends this long after its last scroll event; until then
/// the label overlay is scaled rather than laid out again.
const ZOOM_SETTLE: Duration = Duration::from_millis(150);

/// Make `wake_at` the earlier of itself and `at`.
fn schedule(wake_at: &mut Option<Instant>, at: Instant) {
    *wake_at = Some(wake_at.map_or(at, |w| w.min(at)));
}

/// A tile as the render loop holds it.
struct CachedTile {
    /// `None` for tiles with nothing to draw (absent, empty or failed).
    gpu: Option<GpuTile>,
    labels: Vec<LabelCandidate>,
    pois: Vec<Poi>,
    /// The zoom the style was evaluated at (see [`style_zoom`]).
    style_zoom: u8,
    weight: usize,
}

impl Weigh for CachedTile {
    fn weight(&self) -> usize {
        self.weight
    }
}

/// Everything the application needs that is not window-system state.
pub struct Config {
    pub style: Arc<Style>,
    pub camera: Camera,
    pub max_zoom: u8,
    pub loader: TileLoader,
}

pub struct App {
    style: Arc<Style>,
    max_zoom: u8,
    loader: TileLoader,
    cache: TileCache<CachedTile>,
    /// Tiles the last frame drew (sources of its plan).
    drawn: Vec<TileCoord>,
    controller: ViewController,
    gpu: Option<Gpu>,
    text: TextEngine,
    tracker: OverlayTracker,
    /// Bumped whenever the overlay's contents (loaded tiles, panel) change.
    content: OverlayContent,
    /// The overlay image, reused across layouts.
    overlay_pixels: Vec<u8>,
    /// A zoom gesture counts as in progress until then (the last scroll
    /// event plus [`ZOOM_SETTLE`]).
    zoom_settles_at: Option<Instant>,
    /// When the event loop must wake up to redraw without new input.
    wake_at: Option<Instant>,
    panel: Option<InfoPanel>,
    /// Set when the viewer must stop with an error.
    pub failure: Option<String>,
}

impl App {
    pub fn new(config: Config) -> Self {
        Self {
            style: config.style,
            max_zoom: config.max_zoom,
            loader: config.loader,
            cache: TileCache::new(CACHE_ENTRIES, CACHE_BYTES),
            drawn: Vec::new(),
            controller: ViewController::new(config.camera, 1.0),
            gpu: None,
            text: TextEngine::system(),
            tracker: OverlayTracker::default(),
            content: OverlayContent::default(),
            overlay_pixels: Vec::new(),
            zoom_settles_at: None,
            wake_at: None,
            panel: None,
            failure: None,
        }
    }

    /// Stop the event loop, remembering why.
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        self.failure.get_or_insert(message);
        event_loop.exit();
    }

    fn request_redraw(&self) {
        if let Some(gpu) = &self.gpu {
            gpu.window().request_redraw();
        }
    }

    fn apply(&mut self, outcome: Outcome) {
        if outcome.dismiss_panel && self.panel.take().is_some() {
            self.content.panel += 1;
        }
        if let Some(click) = outcome.click {
            self.click(click);
        }
        if outcome.redraw {
            self.request_redraw();
        }
    }

    fn click(&mut self, click: [f64; 2]) {
        let camera = *self.controller.camera();
        let tile_zoom = camera.tile_zoom(self.max_zoom);
        let visible = camera.visible_tiles(tile_zoom, 0.0);
        // `peek`: picking must not disturb the LRU order.
        let pois = visible
            .iter()
            .filter_map(|v| self.cache.peek(&v.coord))
            .flat_map(|t| t.pois.iter());
        let panel = info::pick(&camera, pois, click).map(|poi| InfoPanel {
            lines: info::describe(poi),
            anchor: click,
        });
        if panel != self.panel {
            self.panel = panel;
            self.content.panel += 1;
            self.request_redraw();
        }
    }

    /// Move finished tiles into the cache (uploading them to the GPU).
    /// Returns whether anything arrived.
    fn drain_loader(&mut self) -> bool {
        let mut any = false;
        while let Some(LoadedTile {
            coord,
            style_zoom,
            result,
        }) = self.loader.try_recv()
        {
            any = true;
            let entry = match result {
                Ok(Some(data)) => {
                    let gpu = self
                        .gpu
                        .as_ref()
                        .and_then(|g| g.renderer().upload_tile(&data.mesh));
                    let weight = data.weight();
                    CachedTile {
                        gpu,
                        labels: data.labels,
                        pois: data.pois,
                        style_zoom: data.style_zoom,
                        weight,
                    }
                }
                Ok(None) => empty_tile(style_zoom),
                Err(e) => {
                    warn!(%coord, "tile unavailable: {e}");
                    empty_tile(style_zoom)
                }
            };
            // Evicted tiles drop their GPU buffers here.
            let evicted = self.cache.insert(coord, entry);
            if !evicted.is_empty() {
                debug!(
                    evicted = evicted.len(),
                    cached = self.cache.len(),
                    "tile cache evicted"
                );
            }
        }
        any
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_none() {
            return;
        }
        let camera = *self.controller.camera();
        let scale = self.controller.scale_factor();
        let tile_zoom = camera.tile_zoom(self.max_zoom);
        let visible = camera.visible_tiles(tile_zoom, 0.0);
        let style_zoom = style_zoom(&camera, tile_zoom);
        self.loader.set_style_zoom(style_zoom);

        // Arrivals must not evict what is on screen (or standing in for
        // it): a view needing more than the budget would reload its own
        // tiles over and over.
        self.cache.set_pinned(
            visible
                .iter()
                .map(|v| v.coord)
                .chain(self.drawn.iter().copied()),
        );
        if self.drain_loader() {
            self.content.labels += 1;
        }

        // Ask for what is missing, nearest first, including a margin.
        let wanted: Vec<TileCoord> = camera
            .visible_tiles(tile_zoom, PREFETCH_MARGIN)
            .into_iter()
            .map(|v| v.coord)
            // Tiles built for another style zoom stay drawn until their
            // replacement arrives.
            .filter(|c| {
                self.cache
                    .peek(c)
                    .is_none_or(|t| t.style_zoom != style_zoom)
            })
            .collect();
        self.loader.request(&wanted);

        let plan = plan_draws(&camera, &visible, |c| self.cache.contains(c));
        // Mark everything in use as recently used.
        self.drawn.clear();
        for item in &plan {
            self.cache.get(&item.source);
            self.drawn.push(item.source);
        }

        let Some(gpu) = self.gpu.as_mut() else { return };
        let size = gpu.size();

        // Labels: re-place when the view or the tiles changed enough,
        // otherwise move and scale the previous layout with the map.
        let now = Instant::now();
        let zooming = match self.zoom_settles_at {
            Some(t) if now < t => {
                // Lay the labels out again once the gesture is over.
                schedule(&mut self.wake_at, t);
                true
            }
            _ => {
                self.zoom_settles_at = None;
                false
            }
        };
        let motion = Motion {
            dragging: self.controller.is_dragging(),
            zooming,
        };
        let layout = self
            .tracker
            .decide(&camera, size, self.content, motion, scale, now);
        if let Layout::KeepUntil(t) = layout {
            schedule(&mut self.wake_at, t);
        }
        if layout == Layout::Now {
            // A stand-in tile may serve several regions; its labels count once.
            let mut seen: Vec<TileCoord> = Vec::new();
            let mut tiles: Vec<TileLabels<'_>> = Vec::new();
            for item in &plan {
                if seen.contains(&item.source) {
                    continue;
                }
                seen.push(item.source);
                if let Some(t) = self.cache.peek(&item.source) {
                    tiles.push(TileLabels {
                        transform: item.transform,
                        labels: &t.labels,
                    });
                }
            }
            render_overlay(
                &mut self.text,
                &OverlayInput {
                    scale,
                    size,
                    tiles: &tiles,
                    panel: self.panel.as_ref(),
                },
                &mut self.overlay_pixels,
            );
            gpu.renderer_mut()
                .upload_overlay(&self.overlay_pixels, size);
            self.tracker.record(&camera, size, self.content, now);
        }
        gpu.renderer_mut()
            .set_overlay_placement(self.tracker.placement(&camera, scale));

        let logical = camera.size();
        let draws: Vec<TileDraw<'_>> = plan
            .iter()
            .filter_map(|item| {
                let tile = self.cache.peek(&item.source)?.gpu.as_ref()?;
                Some(TileDraw {
                    tile,
                    uniform: tile_draw_uniform(
                        item.transform,
                        self.cache.peek(&item.source)?.style_zoom,
                        camera.zoom(),
                        logical,
                        gpu.renderer().linearize(),
                    ),
                    scissor: region_scissor(item.region, scale, size)?,
                })
            })
            .collect();

        match gpu.render(background_color(&self.style, camera.zoom()), &draws) {
            // Skipped frames are redrawn on the next event (for an occluded
            // window, `Occluded(false)`), not in a loop.
            FrameOutcome::Presented | FrameOutcome::Skipped => {}
            FrameOutcome::Retry => gpu.window().request_redraw(),
            FrameOutcome::Reconfigured => {
                // The surface follows the window's current size; keep the
                // camera's logical size in step.
                let size = gpu.window().inner_size();
                self.controller.resize(size.width, size.height);
                gpu.window().request_redraw();
            }
            FrameOutcome::Lost => {
                self.fail(event_loop, "the window surface was lost".to_string());
            }
        }
    }
}

/// The integer zoom the style is evaluated at for tiles of `tile_zoom`:
/// their own, or the camera's once it is zoomed in past the archive's
/// deepest tiles, so line widths and minzoom-gated layers keep following
/// the camera there.
fn style_zoom(camera: &Camera, tile_zoom: u8) -> u8 {
    tile_zoom.max(camera.zoom().floor() as u8)
}

fn empty_tile(style_zoom: u8) -> CachedTile {
    CachedTile {
        gpu: None,
        labels: Vec::new(),
        pois: Vec::new(),
        style_zoom,
        weight: 64,
    }
}

/// The color the style's background layer gives at `zoom` (white if the
/// style has none).
pub fn background_color(style: &Style, zoom: f64) -> Color {
    style
        .layers
        .iter()
        .find_map(|l| match &l.kind {
            LayerKind::Background(bg) if l.is_active_at(zoom) => {
                Some(bg.resolve(&EvalContext::at_zoom(zoom)))
            }
            _ => None,
        })
        .unwrap_or(Color::WHITE)
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let window = match event_loop.create_window(
            WindowAttributes::default()
                .with_title("Osmic Viewer")
                .with_inner_size(LogicalSize::new(1280.0, 800.0)),
        ) {
            Ok(w) => Arc::new(w),
            Err(e) => return self.fail(event_loop, format!("creating the window: {e}")),
        };
        let size = window.inner_size();
        let scale = window.scale_factor();
        let gpu = match Gpu::new(Arc::clone(&window)) {
            Ok(g) => g,
            Err(e) => return self.fail(event_loop, e),
        };
        info!(
            width = size.width,
            height = size.height,
            scale,
            "window ready"
        );
        self.controller
            .set_scale_factor(scale, size.width, size.height);
        self.gpu = Some(gpu);
        self.request_redraw();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::TilesReady => self.request_redraw(),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Sleep until the next scheduled redraw (a zoom settling, coalesced
        // label changes), or until the next event.
        match self.wake_at {
            Some(at) if Instant::now() >= at => {
                self.wake_at = None;
                self.request_redraw();
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),

            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
                self.controller.resize(size.width, size.height);
                self.request_redraw();
            }

            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                // The size that goes with the new factor follows in a
                // `Resized`; use what the window reports now so the logical
                // size is consistent in the meantime.
                if let Some(gpu) = &self.gpu {
                    let size = gpu.window().inner_size();
                    self.controller
                        .set_scale_factor(scale_factor, size.width, size.height);
                }
                self.request_redraw();
            }

            WindowEvent::CursorMoved { position, .. } => {
                let outcome = self.controller.cursor_moved(position.x, position.y);
                self.apply(outcome);
            }

            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let outcome = self.controller.left_button(state == ElementState::Pressed);
                self.apply(outcome);
            }

            WindowEvent::MouseWheel { delta, .. } => {
                let scroll = match delta {
                    MouseScrollDelta::LineDelta(_, y) => Scroll::Lines(f64::from(y)),
                    MouseScrollDelta::PixelDelta(p) => Scroll::Pixels(p.y),
                };
                let outcome = self.controller.scroll(scroll);
                if outcome.redraw {
                    self.zoom_settles_at = Some(Instant::now() + ZOOM_SETTLE);
                }
                self.apply(outcome);
            }

            WindowEvent::RedrawRequested => self.redraw(event_loop),

            // Frames are skipped while occluded; catch up when visible.
            WindowEvent::Occluded(false) => self.request_redraw(),

            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use osmic_style::default_style;

    use super::*;

    #[test]
    fn background_comes_from_the_style() {
        let style = default_style();
        assert_eq!(background_color(&style, 3.0).to_css(), "#f8f4f0");
        assert_eq!(background_color(&Style::new("empty"), 3.0), Color::WHITE);
    }
}
