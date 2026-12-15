//! The typed style model and its MapLibre JSON reader/writer.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use osmic_core::Color;
use serde_json::{Map, Value as Json};

use crate::error::{StyleError, StyleWarning};
use crate::expr::Expr;
use crate::property::{
    Alignment, LineCap, LineJoin, Property, PropertyValue, SymbolPlacement, TextAnchor,
    TextTransform, eval_or,
};
use crate::value::{EvalContext, number_json};

type JsonMap = Map<String, Json>;

/// A vector tile source.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct VectorSource {
    /// TileJSON or `pmtiles://` URL.
    pub url: Option<String>,
    /// Tile URL templates (`{z}/{x}/{y}`), used when `url` is absent.
    pub tiles: Vec<String>,
    /// Lowest zoom the source has tiles for.
    pub min_zoom: Option<u8>,
    /// Highest zoom the source has tiles for (clients overzoom beyond).
    pub max_zoom: Option<u8>,
    /// Attribution shown by clients.
    pub attribution: Option<String>,
    /// `[west, south, east, north]`.
    pub bounds: Option<[f64; 4]>,
}

impl VectorSource {
    /// Parse a `"type": "vector"` source object.
    pub fn from_json(json: &Json, path: &str) -> Result<Self, StyleError> {
        let obj = json
            .as_object()
            .ok_or_else(|| StyleError::invalid(path, "a source must be an object"))?;
        let mut src = Self::default();
        for (key, value) in obj {
            let p = format!("{path}.{key}");
            let string = || {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| StyleError::invalid(&p, "expected a string"))
            };
            let zoom = || {
                value
                    .as_u64()
                    .and_then(|z| u8::try_from(z).ok())
                    .ok_or_else(|| StyleError::invalid(&p, "expected a zoom level"))
            };
            match key.as_str() {
                "type" => {
                    if value != "vector" {
                        let ty = value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_string);
                        return Err(StyleError::unsupported(&p, "source type", ty));
                    }
                }
                "url" => src.url = Some(string()?),
                "attribution" => src.attribution = Some(string()?),
                "minzoom" => src.min_zoom = Some(zoom()?),
                "maxzoom" => src.max_zoom = Some(zoom()?),
                "tiles" => {
                    src.tiles = value
                        .as_array()
                        .and_then(|a| {
                            a.iter()
                                .map(|t| t.as_str().map(str::to_string))
                                .collect::<Option<Vec<_>>>()
                        })
                        .ok_or_else(|| StyleError::invalid(&p, "expected an array of strings"))?;
                }
                "bounds" => {
                    let b = value
                        .as_array()
                        .filter(|a| a.len() == 4)
                        .and_then(|a| a.iter().map(Json::as_f64).collect::<Option<Vec<_>>>())
                        .ok_or_else(|| StyleError::invalid(&p, "expected four numbers"))?;
                    src.bounds = Some([b[0], b[1], b[2], b[3]]);
                }
                "scheme" => {
                    if value != "xyz" {
                        let scheme = value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_string);
                        return Err(StyleError::unsupported(&p, "tile scheme", scheme));
                    }
                }
                other => return Err(StyleError::unsupported(&p, "source property", other)),
            }
        }
        if src.url.is_none() && src.tiles.is_empty() {
            return Err(StyleError::invalid(
                path,
                "a vector source needs `url` or `tiles`",
            ));
        }
        Ok(src)
    }

    /// Serialise to a source object.
    pub fn to_json(&self) -> Json {
        let mut m = JsonMap::new();
        m.insert("type".into(), "vector".into());
        if let Some(url) = &self.url {
            m.insert("url".into(), url.clone().into());
        }
        if !self.tiles.is_empty() {
            m.insert("tiles".into(), self.tiles.clone().into());
        }
        if let Some(z) = self.min_zoom {
            m.insert("minzoom".into(), z.into());
        }
        if let Some(z) = self.max_zoom {
            m.insert("maxzoom".into(), z.into());
        }
        if let Some(a) = &self.attribution {
            m.insert("attribution".into(), a.clone().into());
        }
        if let Some(b) = self.bounds {
            m.insert(
                "bounds".into(),
                b.iter().map(|n| number_json(*n)).collect::<Vec<_>>().into(),
            );
        }
        Json::Object(m)
    }
}

/// `background` layer properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct BackgroundLayer {
    /// `background-color`.
    pub color: Option<Property<Color>>,
    /// `background-opacity`.
    pub opacity: Option<Property<f64>>,
}

/// `fill` layer properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct FillLayer {
    /// `fill-color`.
    pub color: Option<Property<Color>>,
    /// `fill-opacity`.
    pub opacity: Option<Property<f64>>,
}

/// `line` layer properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct LineLayer {
    /// `line-cap`.
    pub cap: Option<Property<LineCap>>,
    /// `line-join`.
    pub join: Option<Property<LineJoin>>,
    /// `line-color`.
    pub color: Option<Property<Color>>,
    /// `line-width`, in pixels.
    pub width: Option<Property<f64>>,
    /// `line-opacity`.
    pub opacity: Option<Property<f64>>,
    /// `line-dasharray`: dash lengths in multiples of the line width.
    pub dasharray: Option<Property<Vec<f64>>>,
}

/// `circle` layer properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct CircleLayer {
    /// `circle-radius`, in pixels.
    pub radius: Option<Property<f64>>,
    /// `circle-color`.
    pub color: Option<Property<Color>>,
    /// `circle-opacity` (the fill only).
    pub opacity: Option<Property<f64>>,
    /// `circle-stroke-color`.
    pub stroke_color: Option<Property<Color>>,
    /// `circle-stroke-width`, in pixels, outside the radius.
    pub stroke_width: Option<Property<f64>>,
    /// `circle-stroke-opacity` (the stroke only).
    pub stroke_opacity: Option<Property<f64>>,
}

/// `symbol` layer properties (text labels only; icons are unsupported).
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct SymbolLayer {
    /// `symbol-placement`.
    pub placement: Option<Property<SymbolPlacement>>,
    /// `symbol-sort-key`: lower keys are placed first.
    pub sort_key: Option<Property<f64>>,
    /// `text-field`.
    pub text_field: Option<Property<String>>,
    /// `text-font`: the font stack, first available name wins.
    pub text_font: Option<Property<Arc<[String]>>>,
    /// `text-size`, in pixels.
    pub text_size: Option<Property<f64>>,
    /// `text-transform`.
    pub text_transform: Option<Property<TextTransform>>,
    /// `text-anchor`.
    pub text_anchor: Option<Property<TextAnchor>>,
    /// `text-offset`, in ems.
    pub text_offset: Option<Property<Vec<f64>>>,
    /// `text-padding`, in pixels.
    pub text_padding: Option<Property<f64>>,
    /// `text-allow-overlap`.
    pub text_allow_overlap: Option<Property<bool>>,
    /// `text-max-angle`, in degrees, for line labels.
    pub text_max_angle: Option<Property<f64>>,
    /// `text-rotation-alignment`.
    pub text_rotation_alignment: Option<Property<Alignment>>,
    /// `text-color`.
    pub text_color: Option<Property<Color>>,
    /// `text-halo-color`.
    pub text_halo_color: Option<Property<Color>>,
    /// `text-halo-width`, in pixels (drawn at most a quarter of the text
    /// size wide, like MapLibre).
    pub text_halo_width: Option<Property<f64>>,
    /// `text-opacity` (text and halo).
    pub text_opacity: Option<Property<f64>>,
}

/// A fill with its resolved paint.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct FillStyle {
    /// Fill color with `fill-opacity` folded into alpha.
    pub color: Color,
}

/// A line with its resolved paint and layout.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct LineStyle {
    /// Line color with `line-opacity` folded into alpha.
    pub color: Color,
    /// Width in logical pixels.
    pub width: f32,
    /// End caps.
    pub cap: LineCap,
    /// Joins.
    pub join: LineJoin,
    /// Dash pattern in multiples of `width`; empty = solid.
    pub dasharray: Vec<f32>,
}

/// A circle with its resolved paint.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct CircleStyle {
    /// Radius in logical pixels.
    pub radius: f32,
    /// Fill color with `circle-opacity` folded into alpha.
    pub color: Color,
    /// Stroke color with `circle-stroke-opacity` folded into alpha.
    pub stroke_color: Color,
    /// Stroke width in logical pixels, drawn outside the radius.
    pub stroke_width: f32,
}

/// A symbol (text label) with its resolved paint and layout.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SymbolStyle {
    /// Where labels attach.
    pub placement: SymbolPlacement,
    /// Placement priority within the layer (lower first).
    pub sort_key: f32,
    /// The label text, after `text-transform`.
    pub text: String,
    /// The font stack.
    pub font: Arc<[String]>,
    /// Size in logical pixels.
    pub size: f32,
    /// Which part of the text sits on the anchor.
    pub anchor: TextAnchor,
    /// Offset in ems.
    pub offset: [f32; 2],
    /// Clearance around the label, in logical pixels.
    pub padding: f32,
    /// Whether the label may overlap others.
    pub allow_overlap: bool,
    /// Largest bend between neighbouring glyphs of a line label.
    pub max_angle_degrees: f32,
    /// How glyphs are rotated.
    pub rotation_alignment: Alignment,
    /// Text color with `text-opacity` folded into alpha.
    pub color: Color,
    /// Halo color with `text-opacity` folded into alpha.
    pub halo_color: Color,
    /// Halo width in logical pixels.
    pub halo_width: f32,
}

/// MapLibre's `text-font` default, built once.
static DEFAULT_TEXT_FONT: LazyLock<Arc<[String]>> = LazyLock::new(|| {
    Arc::from([
        "Open Sans Regular".to_string(),
        "Arial Unicode MS Regular".to_string(),
    ])
});

fn opacity(p: &Option<Property<f64>>, ctx: &EvalContext<'_>) -> f32 {
    eval_or(p, ctx, 1.0).clamp(0.0, 1.0) as f32
}

impl BackgroundLayer {
    /// Background color with opacity folded in.
    pub fn resolve(&self, ctx: &EvalContext<'_>) -> Color {
        eval_or(&self.color, ctx, Color::BLACK).with_opacity(opacity(&self.opacity, ctx))
    }
}

impl FillLayer {
    /// The paint for the feature (and zoom) in `ctx`.
    pub fn resolve(&self, ctx: &EvalContext<'_>) -> FillStyle {
        FillStyle {
            color: eval_or(&self.color, ctx, Color::BLACK)
                .with_opacity(opacity(&self.opacity, ctx)),
        }
    }
}

impl LineLayer {
    /// The paint and layout for the feature (and zoom) in `ctx`.
    pub fn resolve(&self, ctx: &EvalContext<'_>) -> LineStyle {
        LineStyle {
            color: eval_or(&self.color, ctx, Color::BLACK)
                .with_opacity(opacity(&self.opacity, ctx)),
            width: eval_or(&self.width, ctx, 1.0).max(0.0) as f32,
            cap: eval_or(&self.cap, ctx, LineCap::Butt),
            join: eval_or(&self.join, ctx, LineJoin::Miter),
            dasharray: eval_or(&self.dasharray, ctx, Vec::new())
                .into_iter()
                .map(|d| d as f32)
                .collect(),
        }
    }
}

impl CircleLayer {
    /// `circle-opacity` applies to the fill only and
    /// `circle-stroke-opacity` to the stroke only, as in MapLibre.
    pub fn resolve(&self, ctx: &EvalContext<'_>) -> CircleStyle {
        CircleStyle {
            radius: eval_or(&self.radius, ctx, 5.0).max(0.0) as f32,
            color: eval_or(&self.color, ctx, Color::BLACK)
                .with_opacity(opacity(&self.opacity, ctx)),
            stroke_color: eval_or(&self.stroke_color, ctx, Color::BLACK)
                .with_opacity(opacity(&self.stroke_opacity, ctx)),
            stroke_width: eval_or(&self.stroke_width, ctx, 0.0).max(0.0) as f32,
        }
    }
}

impl SymbolLayer {
    /// The paint and layout for the feature (and zoom) in `ctx`.
    pub fn resolve(&self, ctx: &EvalContext<'_>) -> SymbolStyle {
        let op = opacity(&self.text_opacity, ctx);
        // Missing offset components are 0, so the default needs no
        // allocation.
        let offset = eval_or(&self.text_offset, ctx, Vec::new());
        let text = eval_or(&self.text_field, ctx, String::new());
        SymbolStyle {
            placement: eval_or(&self.placement, ctx, SymbolPlacement::Point),
            sort_key: eval_or(&self.sort_key, ctx, 0.0) as f32,
            text: match eval_or(&self.text_transform, ctx, TextTransform::None) {
                TextTransform::None => text,
                transform => transform.apply(&text),
            },
            font: match &self.text_font {
                Some(p) => p.evaluate(ctx, &DEFAULT_TEXT_FONT),
                None => Arc::clone(&DEFAULT_TEXT_FONT),
            },
            size: eval_or(&self.text_size, ctx, 16.0).max(0.0) as f32,
            anchor: eval_or(&self.text_anchor, ctx, TextAnchor::Center),
            offset: [
                offset.first().copied().unwrap_or(0.0) as f32,
                offset.get(1).copied().unwrap_or(0.0) as f32,
            ],
            padding: eval_or(&self.text_padding, ctx, 2.0).max(0.0) as f32,
            allow_overlap: eval_or(&self.text_allow_overlap, ctx, false),
            max_angle_degrees: eval_or(&self.text_max_angle, ctx, 45.0) as f32,
            rotation_alignment: eval_or(&self.text_rotation_alignment, ctx, Alignment::Auto),
            color: eval_or(&self.text_color, ctx, Color::BLACK).with_opacity(op),
            halo_color: eval_or(&self.text_halo_color, ctx, Color::TRANSPARENT).with_opacity(op),
            halo_width: eval_or(&self.text_halo_width, ctx, 0.0).max(0.0) as f32,
        }
    }
}

/// What a layer draws.
// A style holds tens of layers, so the size of the symbol variant is
// immaterial; boxing it would only make construction clumsier.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum LayerKind {
    /// `background`: a color under (or over) everything.
    Background(BackgroundLayer),
    /// `fill`: polygons.
    Fill(FillLayer),
    /// `line`: strokes.
    Line(LineLayer),
    /// `circle`: dots at points.
    Circle(CircleLayer),
    /// `symbol`: text labels.
    Symbol(SymbolLayer),
}

impl LayerKind {
    /// The style-spec `type` string.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Background(_) => "background",
            Self::Fill(_) => "fill",
            Self::Line(_) => "line",
            Self::Circle(_) => "circle",
            Self::Symbol(_) => "symbol",
        }
    }
}

/// Whether any of the given properties satisfies `pred`.
macro_rules! any_property {
    ($pred:ident; $($p:expr),+ $(,)?) => {
        false $(|| $p.as_ref().is_some_and(|p| p.$pred()))+
    };
}

impl LayerKind {
    /// Whether any property varies between features (reads attributes), so
    /// the resolved style must be evaluated per feature.
    pub fn is_data_driven(&self) -> bool {
        match self {
            Self::Background(l) => any_property!(depends_on_feature; l.color, l.opacity),
            Self::Fill(l) => any_property!(depends_on_feature; l.color, l.opacity),
            Self::Line(l) => {
                any_property!(depends_on_feature; l.cap, l.join, l.color, l.width, l.opacity, l.dasharray)
            }
            Self::Circle(l) => {
                any_property!(depends_on_feature; l.radius, l.color, l.opacity, l.stroke_color, l.stroke_width, l.stroke_opacity)
            }
            Self::Symbol(l) => any_property!(
                depends_on_feature; l.placement, l.sort_key, l.text_field, l.text_font, l.text_size,
                l.text_transform, l.text_anchor, l.text_offset, l.text_padding, l.text_allow_overlap,
                l.text_max_angle, l.text_rotation_alignment, l.text_color, l.text_halo_color,
                l.text_halo_width, l.text_opacity
            ),
        }
    }

    /// Whether the size of a line or circle (its width or radius) changes
    /// with zoom, so renderers that interpolate between integer zooms need
    /// the value at two zoom levels.
    pub fn size_depends_on_zoom(&self) -> bool {
        match self {
            Self::Line(l) => any_property!(depends_on_zoom; l.width),
            Self::Circle(l) => any_property!(depends_on_zoom; l.radius, l.stroke_width),
            _ => false,
        }
    }
}

/// One style layer.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Layer {
    /// Unique layer id.
    pub id: String,
    /// Source id (absent for `background`).
    pub source: Option<String>,
    /// Vector-tile layer within the source.
    pub source_layer: Option<String>,
    /// Inclusive lower zoom bound.
    pub min_zoom: Option<f64>,
    /// Exclusive upper zoom bound.
    pub max_zoom: Option<f64>,
    /// Which features the layer draws (legacy filters are normalised).
    pub filter: Option<Expr>,
    /// `layout.visibility`.
    pub visible: bool,
    /// Opaque editor metadata, preserved verbatim.
    pub metadata: Option<Json>,
    /// The layer type and its properties.
    pub kind: LayerKind,
}

impl Layer {
    /// A visible layer with no zoom range or filter.
    pub fn new(id: impl Into<String>, kind: LayerKind) -> Self {
        Self {
            id: id.into(),
            source: None,
            source_layer: None,
            min_zoom: None,
            max_zoom: None,
            filter: None,
            visible: true,
            metadata: None,
            kind,
        }
    }

    /// Bind the layer to a vector-tile layer of `source`.
    pub fn from_source(mut self, source: &str, source_layer: &str) -> Self {
        self.source = Some(source.to_string());
        self.source_layer = Some(source_layer.to_string());
        self
    }

    /// Restrict the layer to `[min, max)` zoom levels.
    pub fn zoom_range(mut self, min: Option<f64>, max: Option<f64>) -> Self {
        self.min_zoom = min;
        self.max_zoom = max;
        self
    }

    /// Set the filter.
    pub fn with_filter(mut self, filter: Expr) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Whether the layer draws at `zoom` (visibility and zoom range).
    pub fn is_active_at(&self, zoom: f64) -> bool {
        self.visible
            && self.min_zoom.is_none_or(|min| zoom >= min)
            && self.max_zoom.is_none_or(|max| zoom < max)
    }

    /// Whether the filter accepts the feature in `ctx`.
    pub fn accepts(&self, ctx: &EvalContext<'_>) -> bool {
        self.filter.as_ref().is_none_or(|f| f.evaluate_bool(ctx))
    }
}

/// A style document: sources plus an ordered list of layers.
///
/// `sources` is kept as the raw JSON object so callers (for example the tile
/// server) can rewrite it freely; it is validated on parse and exposed typed
/// through [`Style::vector_source`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Style {
    /// Style spec version; always 8.
    pub version: u8,
    /// Display name (omitted from JSON when empty).
    pub name: String,
    /// Glyph (SDF font) URL template used by MapLibre clients for text.
    pub glyphs: Option<String>,
    /// Initial `[lon, lat]`.
    pub center: Option<[f64; 2]>,
    /// Initial zoom.
    pub zoom: Option<f64>,
    /// Opaque editor metadata, preserved verbatim.
    pub metadata: Option<Json>,
    /// The `sources` object, raw (validated on parse).
    pub sources: Json,
    /// The layers, bottom to top.
    pub layers: Vec<Layer>,
}

const UNSUPPORTED_LAYER_TYPES: &[&str] = &[
    "raster",
    "hillshade",
    "color-relief",
    "fill-extrusion",
    "heatmap",
    "sky",
    "model",
];

impl Style {
    /// An empty version-8 style.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: 8,
            name: name.into(),
            glyphs: None,
            center: None,
            zoom: None,
            metadata: None,
            sources: Json::Object(JsonMap::new()),
            layers: Vec::new(),
        }
    }

    /// Parse a style from JSON text.
    pub fn from_json(text: &str) -> Result<Self, StyleError> {
        let json: Json = serde_json::from_str(text).map_err(|e| StyleError::Json(e.to_string()))?;
        Self::from_value(&json)
    }

    /// Parse a style from a JSON value.
    ///
    /// Strict: the first unsupported construct is an error. See
    /// [`Style::from_value_lenient`] to load styles that use constructs
    /// this crate does not implement.
    pub fn from_value(json: &Json) -> Result<Self, StyleError> {
        Self::parse(json, &mut Sink::strict())
    }

    /// Parse a style from JSON text, skipping what is not supported.
    ///
    /// Like [`Style::from_json`], but a construct this crate does not
    /// implement ([`StyleError::Unsupported`]) is skipped at the smallest
    /// safe unit and reported in the returned warnings instead of failing
    /// the whole style:
    ///
    /// * an unknown top-level key, a non-zero `bearing` or `pitch`, an
    ///   unknown layer key, an unknown source property: ignored;
    /// * an unsupported layout or paint property, or a supported property
    ///   whose value uses an unsupported expression operator or legacy
    ///   function: that property is ignored (its default applies);
    /// * an unsupported layer type, an unsupported construct in the
    ///   `filter` (drawing the layer unfiltered would be wrong), or an
    ///   unusable `text-field` (the layer would have no text): the whole
    ///   layer is dropped, as is a layer on a dropped source;
    /// * an unsupported source type or tile scheme: the source is dropped.
    ///
    /// Malformed input ([`StyleError::Invalid`], invalid JSON, a style
    /// version other than 8, an unknown layer type) is still an error. The
    /// parsed style round-trips through [`Style::to_value`] like a strict
    /// one; the warnings are the only record of what was left out.
    pub fn from_json_lenient(text: &str) -> Result<(Self, Vec<StyleWarning>), StyleError> {
        let json: Json = serde_json::from_str(text).map_err(|e| StyleError::Json(e.to_string()))?;
        Self::from_value_lenient(&json)
    }

    /// [`Style::from_json_lenient`] for a JSON value.
    pub fn from_value_lenient(json: &Json) -> Result<(Self, Vec<StyleWarning>), StyleError> {
        let mut warnings = Vec::new();
        let style = Self::parse(json, &mut Sink::lenient(&mut warnings))?;
        Ok((style, warnings))
    }

    fn parse(json: &Json, sink: &mut Sink<'_>) -> Result<Self, StyleError> {
        let obj = json
            .as_object()
            .ok_or_else(|| StyleError::invalid("style", "a style must be a JSON object"))?;
        let mut style = Style::new("");
        let mut layers_json: &[Json] = &[];
        let mut saw_version = false;
        let mut dropped_sources: HashSet<&str> = HashSet::new();
        for (key, value) in obj {
            let path = key.as_str();
            match path {
                "version" => {
                    saw_version = true;
                    if value != 8 {
                        return Err(StyleError::invalid(
                            path,
                            "only style version 8 is supported",
                        ));
                    }
                }
                "name" => {
                    style.name = value
                        .as_str()
                        .ok_or_else(|| StyleError::invalid(path, "expected a string"))?
                        .to_string();
                }
                "glyphs" => {
                    style.glyphs = Some(
                        value
                            .as_str()
                            .ok_or_else(|| StyleError::invalid(path, "expected a string"))?
                            .to_string(),
                    );
                }
                "metadata" => style.metadata = Some(value.clone()),
                "center" => {
                    let c = value
                        .as_array()
                        .filter(|a| a.len() == 2)
                        .and_then(|a| a.iter().map(Json::as_f64).collect::<Option<Vec<_>>>())
                        .ok_or_else(|| StyleError::invalid(path, "expected [lon, lat]"))?;
                    style.center = Some([c[0], c[1]]);
                }
                "zoom" => {
                    style.zoom = Some(
                        value
                            .as_f64()
                            .ok_or_else(|| StyleError::invalid(path, "expected a number"))?,
                    );
                }
                "bearing" | "pitch" => {
                    if value.as_f64() != Some(0.0) {
                        sink.tolerate(StyleError::unsupported(
                            path,
                            "style property",
                            format!("non-zero {path}"),
                        ))?;
                    }
                }
                "sources" => {
                    let sources = value
                        .as_object()
                        .ok_or_else(|| StyleError::invalid(path, "expected an object"))?;
                    let mut kept = JsonMap::new();
                    for (id, src) in sources {
                        if let Some(src) = parse_source(src, &format!("sources.{id}"), sink)? {
                            kept.insert(id.clone(), src);
                        } else {
                            dropped_sources.insert(id.as_str());
                        }
                    }
                    style.sources = Json::Object(kept);
                }
                "layers" => {
                    layers_json = value
                        .as_array()
                        .ok_or_else(|| StyleError::invalid(path, "expected an array"))?;
                }
                // Properties that cannot change what is drawn here: `sprite`
                // only serves `icon-image` (itself unsupported, so a layer
                // using it fails), `light` only extrusions and hillshade,
                // `transition` animates changes, and `id` is a label. They
                // are accepted and dropped (not written back by `to_value`).
                "sprite" | "light" | "transition" | "id" => {}
                other => sink.tolerate(StyleError::unsupported(other, "style property", other))?,
            }
        }
        if !saw_version {
            return Err(StyleError::invalid("version", "missing"));
        }
        let mut ids = HashSet::new();
        for (i, layer_json) in layers_json.iter().enumerate() {
            let path = format!("layers[{i}]");
            let Some(layer) = Layer::parse(layer_json, &path, sink)? else {
                continue;
            };
            if let Some(source) = layer.source.as_deref()
                && dropped_sources.contains(source)
            {
                sink.tolerate(StyleError::unsupported(
                    &format!("{path}.source"),
                    "source",
                    source,
                ))?;
                continue;
            }
            if !ids.insert(layer.id.clone()) {
                return Err(StyleError::invalid(
                    &format!("layers[{i}].id"),
                    format!("duplicate layer id `{}`", layer.id),
                ));
            }
            if let Some(source) = &layer.source
                && style.sources.get(source).is_none()
            {
                return Err(StyleError::invalid(
                    &format!("layers[{i}].source"),
                    format!("unknown source `{source}`"),
                ));
            }
            style.layers.push(layer);
        }
        Ok(style)
    }

    /// Serialise to a JSON value.
    pub fn to_value(&self) -> Json {
        let mut m = JsonMap::new();
        m.insert("version".into(), self.version.into());
        if !self.name.is_empty() {
            m.insert("name".into(), self.name.clone().into());
        }
        if let Some(md) = &self.metadata {
            m.insert("metadata".into(), md.clone());
        }
        if let Some([lon, lat]) = self.center {
            m.insert(
                "center".into(),
                vec![number_json(lon), number_json(lat)].into(),
            );
        }
        if let Some(z) = self.zoom {
            m.insert("zoom".into(), number_json(z));
        }
        if let Some(g) = &self.glyphs {
            m.insert("glyphs".into(), g.clone().into());
        }
        m.insert("sources".into(), self.sources.clone());
        m.insert(
            "layers".into(),
            self.layers
                .iter()
                .map(Layer::to_json)
                .collect::<Vec<_>>()
                .into(),
        );
        Json::Object(m)
    }

    /// Serialise to pretty-printed MapLibre style JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).expect("a JSON value always serialises")
    }

    /// The typed vector source `id`, if present and valid.
    pub fn vector_source(&self, id: &str) -> Option<VectorSource> {
        VectorSource::from_json(self.sources.get(id)?, id).ok()
    }

    /// Insert or replace the vector source `id`.
    pub fn set_vector_source(&mut self, id: &str, source: &VectorSource) {
        if !self.sources.is_object() {
            self.sources = Json::Object(JsonMap::new());
        }
        if let Some(map) = self.sources.as_object_mut() {
            map.insert(id.to_string(), source.to_json());
        }
    }

    /// The layer with the given id.
    pub fn layer(&self, id: &str) -> Option<&Layer> {
        self.layers.iter().find(|l| l.id == id)
    }
}

impl Layer {
    /// Parse one layer object found at `path`.
    pub fn from_json(json: &Json, path: &str) -> Result<Self, StyleError> {
        Self::parse(json, path, &mut Sink::strict())?
            .ok_or_else(|| StyleError::invalid(path, "layer dropped"))
    }

    /// `None`: the layer uses a construct that cannot be skipped and the
    /// sink is lenient, so it is dropped (the warning is already recorded).
    fn parse(json: &Json, path: &str, sink: &mut Sink<'_>) -> Result<Option<Self>, StyleError> {
        let parsed = Self::parse_layer(json, path, sink);
        sink.layer = None;
        parsed
    }

    fn parse_layer(
        json: &Json,
        path: &str,
        sink: &mut Sink<'_>,
    ) -> Result<Option<Self>, StyleError> {
        let obj = json
            .as_object()
            .ok_or_else(|| StyleError::invalid(path, "a layer must be an object"))?;
        let get_str = |key: &str| -> Result<Option<String>, StyleError> {
            obj.get(key)
                .map(|v| {
                    v.as_str().map(str::to_string).ok_or_else(|| {
                        StyleError::invalid(&format!("{path}.{key}"), "expected a string")
                    })
                })
                .transpose()
        };
        let get_num = |key: &str| -> Result<Option<f64>, StyleError> {
            obj.get(key)
                .map(|v| {
                    v.as_f64().ok_or_else(|| {
                        StyleError::invalid(&format!("{path}.{key}"), "expected a number")
                    })
                })
                .transpose()
        };
        let id =
            get_str("id")?.ok_or_else(|| StyleError::invalid(&format!("{path}.id"), "missing"))?;
        sink.layer = Some(id.clone());
        let ty = get_str("type")?
            .ok_or_else(|| StyleError::invalid(&format!("{path}.type"), "missing"))?;
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "id" | "type"
                    | "source"
                    | "source-layer"
                    | "minzoom"
                    | "maxzoom"
                    | "filter"
                    | "layout"
                    | "paint"
                    | "metadata"
            ) {
                sink.tolerate(StyleError::unsupported(
                    &format!("{path}.{key}"),
                    "layer property",
                    key,
                ))?;
            }
        }
        let section = |key: &str| -> Result<Option<&JsonMap>, StyleError> {
            obj.get(key)
                .map(|v| {
                    v.as_object().ok_or_else(|| {
                        StyleError::invalid(&format!("{path}.{key}"), "expected an object")
                    })
                })
                .transpose()
        };
        let (layout, paint) = (section("layout")?, section("paint")?);
        let parsed = parse_kind(&ty, layout, paint, path, sink);
        let (kind, visible) = match parsed {
            Ok(k) => k,
            Err(e) => return sink.drop_layer(e),
        };

        let filter = match obj
            .get("filter")
            .map(|f| Expr::parse_filter(f, &format!("{path}.filter")))
            .transpose()
        {
            Ok(f) => f,
            Err(e) => return sink.drop_layer(e),
        };
        let source = get_str("source")?;
        let source_layer = get_str("source-layer")?;
        if !matches!(kind, LayerKind::Background(_)) {
            if source.is_none() {
                return Err(StyleError::invalid(&format!("{path}.source"), "missing"));
            }
            if source_layer.is_none() {
                return Err(StyleError::invalid(
                    &format!("{path}.source-layer"),
                    "missing (required for vector sources)",
                ));
            }
        }
        Ok(Some(Self {
            id,
            source,
            source_layer,
            min_zoom: get_num("minzoom")?,
            max_zoom: get_num("maxzoom")?,
            filter,
            visible,
            metadata: obj.get("metadata").cloned(),
            kind,
        }))
    }

    /// Serialise to a layer object.
    pub fn to_json(&self) -> Json {
        let mut m = JsonMap::new();
        m.insert("id".into(), self.id.clone().into());
        m.insert("type".into(), self.kind.type_name().into());
        if let Some(s) = &self.source {
            m.insert("source".into(), s.clone().into());
        }
        if let Some(s) = &self.source_layer {
            m.insert("source-layer".into(), s.clone().into());
        }
        if let Some(z) = self.min_zoom {
            m.insert("minzoom".into(), number_json(z));
        }
        if let Some(z) = self.max_zoom {
            m.insert("maxzoom".into(), number_json(z));
        }
        if let Some(f) = &self.filter {
            m.insert("filter".into(), f.to_json());
        }
        if let Some(md) = &self.metadata {
            m.insert("metadata".into(), md.clone());
        }
        let (mut layout, mut paint) = (JsonMap::new(), JsonMap::new());
        if !self.visible {
            layout.insert("visibility".into(), "none".into());
        }
        write_props(&self.kind, &mut layout, &mut paint);
        if !layout.is_empty() {
            m.insert("layout".into(), Json::Object(layout));
        }
        if !paint.is_empty() {
            m.insert("paint".into(), Json::Object(paint));
        }
        Json::Object(m)
    }
}

fn put<T: PropertyValue>(map: &mut JsonMap, key: &str, p: &Option<Property<T>>) {
    if let Some(p) = p {
        map.insert(key.to_string(), p.to_json());
    }
}

fn write_props(kind: &LayerKind, layout: &mut JsonMap, paint: &mut JsonMap) {
    match kind {
        LayerKind::Background(b) => {
            put(paint, "background-color", &b.color);
            put(paint, "background-opacity", &b.opacity);
        }
        LayerKind::Fill(f) => {
            put(paint, "fill-color", &f.color);
            put(paint, "fill-opacity", &f.opacity);
        }
        LayerKind::Line(l) => {
            put(layout, "line-cap", &l.cap);
            put(layout, "line-join", &l.join);
            put(paint, "line-color", &l.color);
            put(paint, "line-width", &l.width);
            put(paint, "line-opacity", &l.opacity);
            put(paint, "line-dasharray", &l.dasharray);
        }
        LayerKind::Circle(c) => {
            put(paint, "circle-radius", &c.radius);
            put(paint, "circle-color", &c.color);
            put(paint, "circle-opacity", &c.opacity);
            put(paint, "circle-stroke-color", &c.stroke_color);
            put(paint, "circle-stroke-width", &c.stroke_width);
            put(paint, "circle-stroke-opacity", &c.stroke_opacity);
        }
        LayerKind::Symbol(s) => {
            put(layout, "symbol-placement", &s.placement);
            put(layout, "symbol-sort-key", &s.sort_key);
            put(layout, "text-field", &s.text_field);
            put(layout, "text-font", &s.text_font);
            put(layout, "text-size", &s.text_size);
            put(layout, "text-transform", &s.text_transform);
            put(layout, "text-anchor", &s.text_anchor);
            put(layout, "text-offset", &s.text_offset);
            put(layout, "text-padding", &s.text_padding);
            put(layout, "text-allow-overlap", &s.text_allow_overlap);
            put(layout, "text-max-angle", &s.text_max_angle);
            put(
                layout,
                "text-rotation-alignment",
                &s.text_rotation_alignment,
            );
            put(paint, "text-color", &s.text_color);
            put(paint, "text-halo-color", &s.text_halo_color);
            put(paint, "text-halo-width", &s.text_halo_width);
            put(paint, "text-opacity", &s.text_opacity);
        }
    }
}

/// Collects what a lenient parse skipped; strict (`None`) parses fail on
/// the first unsupported construct instead.
struct Sink<'a> {
    warnings: Option<&'a mut Vec<StyleWarning>>,
    /// The id of the layer being parsed, once known.
    layer: Option<String>,
}

impl<'a> Sink<'a> {
    fn strict() -> Self {
        Self {
            warnings: None,
            layer: None,
        }
    }

    fn lenient(warnings: &'a mut Vec<StyleWarning>) -> Self {
        Self {
            warnings: Some(warnings),
            layer: None,
        }
    }
}

impl Sink<'_> {
    /// Skip `error` if it is an unsupported construct and the parse is
    /// lenient (recording it); otherwise fail with it.
    fn tolerate(&mut self, error: StyleError) -> Result<(), StyleError> {
        match (&mut self.warnings, &error) {
            (Some(warnings), StyleError::Unsupported { .. }) => {
                warnings.push(StyleWarning::new(self.layer.clone(), error));
                Ok(())
            }
            _ => Err(error),
        }
    }

    /// Drop the whole layer for `error`, if it can be skipped.
    fn drop_layer<T>(&mut self, error: StyleError) -> Result<Option<T>, StyleError> {
        self.tolerate(error).map(|()| None)
    }

    /// A property value; one that cannot be used is skipped (`None`) when
    /// lenient.
    fn prop<T: PropertyValue>(
        &mut self,
        value: &Json,
        path: &str,
    ) -> Result<Option<Property<T>>, StyleError> {
        match Property::parse(value, path) {
            Ok(p) => Ok(Some(p)),
            Err(e) => self.tolerate(e).map(|()| None),
        }
    }
}

/// A vector source, or `None` if it is unsupported and the parse is
/// lenient. An unknown source property is removed from the kept copy.
fn parse_source(src: &Json, path: &str, sink: &mut Sink<'_>) -> Result<Option<Json>, StyleError> {
    let mut src = src.clone();
    loop {
        match VectorSource::from_json(&src, path) {
            Ok(_) => return Ok(Some(src)),
            Err(e @ StyleError::Unsupported { kind, .. }) if sink.warnings.is_some() => {
                let property = (kind == "source property")
                    .then(|| e.construct().map(str::to_string))
                    .flatten();
                sink.tolerate(e)?;
                let removed = match (property, src.as_object_mut()) {
                    (Some(key), Some(obj)) => obj.remove(&key).is_some(),
                    _ => false,
                };
                if !removed {
                    return Ok(None);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// `text-field`: an expression or a literal, with the legacy `{name}` token
/// shorthand for a single whole-string attribute reference.
fn text_field(value: &Json, path: &str) -> Result<Option<Property<String>>, StyleError> {
    if let Some(s) = value.as_str()
        && s.contains(['{', '}'])
    {
        let key = s
            .strip_prefix('{')
            .and_then(|r| r.strip_suffix('}'))
            .filter(|k| !k.is_empty() && !k.contains(['{', '}']));
        return match key {
            Some(k) => Ok(Some(Property::Expr(Expr::get(k)))),
            None => Err(StyleError::unsupported(path, "text-field syntax", s)),
        };
    }
    Property::parse(value, path).map(Some)
}

fn parse_kind(
    ty: &str,
    layout: Option<&JsonMap>,
    paint: Option<&JsonMap>,
    path: &str,
    sink: &mut Sink<'_>,
) -> Result<(LayerKind, bool), StyleError> {
    let mut visible = true;
    let empty = JsonMap::new();
    let (layout, paint) = (layout.unwrap_or(&empty), paint.unwrap_or(&empty));
    let unsupported = |section: &str, key: &str| {
        StyleError::unsupported(&format!("{path}.{section}.{key}"), "property", key)
    };

    // `visibility` is common to every layout section.
    let mut layout_props: Vec<(&String, &Json)> = Vec::new();
    for (key, value) in layout {
        if key == "visibility" {
            visible = match value.as_str() {
                Some("visible") => true,
                Some("none") => false,
                _ => {
                    return Err(StyleError::invalid(
                        &format!("{path}.layout.visibility"),
                        "expected `visible` or `none`",
                    ));
                }
            };
        } else {
            layout_props.push((key, value));
        }
    }
    let lp = |key: &str| format!("{path}.layout.{key}");
    let pp = |key: &str| format!("{path}.paint.{key}");

    let kind = match ty {
        "background" => {
            let mut l = BackgroundLayer::default();
            for (k, _) in &layout_props {
                sink.tolerate(unsupported("layout", k))?;
            }
            for (k, v) in paint {
                match k.as_str() {
                    "background-color" => l.color = sink.prop(v, &pp(k))?,
                    "background-opacity" => l.opacity = sink.prop(v, &pp(k))?,
                    _ => sink.tolerate(unsupported("paint", k))?,
                }
            }
            LayerKind::Background(l)
        }
        "fill" => {
            let mut l = FillLayer::default();
            for (k, _) in &layout_props {
                sink.tolerate(unsupported("layout", k))?;
            }
            for (k, v) in paint {
                match k.as_str() {
                    "fill-color" => l.color = sink.prop(v, &pp(k))?,
                    "fill-opacity" => l.opacity = sink.prop(v, &pp(k))?,
                    _ => sink.tolerate(unsupported("paint", k))?,
                }
            }
            LayerKind::Fill(l)
        }
        "line" => {
            let mut l = LineLayer::default();
            for (k, v) in &layout_props {
                match k.as_str() {
                    "line-cap" => l.cap = sink.prop(v, &lp(k))?,
                    "line-join" => l.join = sink.prop(v, &lp(k))?,
                    _ => sink.tolerate(unsupported("layout", k))?,
                }
            }
            for (k, v) in paint {
                match k.as_str() {
                    "line-color" => l.color = sink.prop(v, &pp(k))?,
                    "line-width" => l.width = sink.prop(v, &pp(k))?,
                    "line-opacity" => l.opacity = sink.prop(v, &pp(k))?,
                    "line-dasharray" => l.dasharray = sink.prop(v, &pp(k))?,
                    _ => sink.tolerate(unsupported("paint", k))?,
                }
            }
            LayerKind::Line(l)
        }
        "circle" => {
            let mut l = CircleLayer::default();
            for (k, _) in &layout_props {
                sink.tolerate(unsupported("layout", k))?;
            }
            for (k, v) in paint {
                match k.as_str() {
                    "circle-radius" => l.radius = sink.prop(v, &pp(k))?,
                    "circle-color" => l.color = sink.prop(v, &pp(k))?,
                    "circle-opacity" => l.opacity = sink.prop(v, &pp(k))?,
                    "circle-stroke-color" => l.stroke_color = sink.prop(v, &pp(k))?,
                    "circle-stroke-width" => l.stroke_width = sink.prop(v, &pp(k))?,
                    "circle-stroke-opacity" => l.stroke_opacity = sink.prop(v, &pp(k))?,
                    _ => sink.tolerate(unsupported("paint", k))?,
                }
            }
            LayerKind::Circle(l)
        }
        "symbol" => {
            let mut l = SymbolLayer::default();
            for (k, v) in &layout_props {
                let p = lp(k);
                match k.as_str() {
                    "symbol-placement" => l.placement = sink.prop(v, &p)?,
                    "symbol-sort-key" => l.sort_key = sink.prop(v, &p)?,
                    "text-field" => l.text_field = text_field(v, &p)?,
                    "text-font" => l.text_font = sink.prop(v, &p)?,
                    "text-size" => l.text_size = sink.prop(v, &p)?,
                    "text-transform" => l.text_transform = sink.prop(v, &p)?,
                    "text-anchor" => l.text_anchor = sink.prop(v, &p)?,
                    "text-offset" => l.text_offset = sink.prop(v, &p)?,
                    "text-padding" => l.text_padding = sink.prop(v, &p)?,
                    "text-allow-overlap" => l.text_allow_overlap = sink.prop(v, &p)?,
                    "text-max-angle" => l.text_max_angle = sink.prop(v, &p)?,
                    "text-rotation-alignment" => l.text_rotation_alignment = sink.prop(v, &p)?,
                    _ => sink.tolerate(unsupported("layout", k))?,
                }
            }
            for (k, v) in paint {
                let p = pp(k);
                match k.as_str() {
                    "text-color" => l.text_color = sink.prop(v, &p)?,
                    "text-halo-color" => l.text_halo_color = sink.prop(v, &p)?,
                    "text-halo-width" => l.text_halo_width = sink.prop(v, &p)?,
                    "text-opacity" => l.text_opacity = sink.prop(v, &p)?,
                    _ => sink.tolerate(unsupported("paint", k))?,
                }
            }
            LayerKind::Symbol(l)
        }
        other if UNSUPPORTED_LAYER_TYPES.contains(&other) => {
            return Err(StyleError::unsupported(
                &format!("{path}.type"),
                "layer type",
                other,
            ));
        }
        other => {
            return Err(StyleError::invalid(
                &format!("{path}.type"),
                format!("unknown layer type `{other}`"),
            ));
        }
    };
    Ok((kind, visible))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn doc(layers: Json) -> Json {
        json!({
            "version": 8,
            "sources": {"s": {"type": "vector", "tiles": ["http://x/{z}/{x}/{y}.mvt"]}},
            "layers": layers,
        })
    }

    fn layer(extra: Json) -> Json {
        let mut base = json!({"id": "l", "source": "s", "source-layer": "highway"});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    }

    #[test]
    fn parses_a_maplibre_document_with_legacy_filter_and_token_text() {
        let style = Style::from_value(&doc(json!([
            {"id": "bg", "type": "background", "paint": {"background-color": "hsl(30, 40%, 95%)"}},
            layer(json!({
                "type": "line",
                "filter": ["all", ["==", "class", "primary"], ["!has", "tunnel"]],
                "layout": {"line-cap": "round"},
                "paint": {"line-color": "rgb(255, 0, 0)", "line-width": ["interpolate", ["linear"], ["zoom"], 5, 1, 15, 5], "line-dasharray": [2, 1]},
            })),
            layer(json!({
                "id": "t", "type": "symbol",
                "layout": {"text-field": "{name}", "symbol-placement": "line", "text-size": 12},
                "paint": {"text-color": "#333", "text-halo-width": 1.5},
            })),
        ])))
        .unwrap();
        assert_eq!(style.layers.len(), 3);
        let LayerKind::Line(line) = &style.layers[1].kind else {
            panic!()
        };
        let props = [("class", "primary")];
        let s = line.resolve(&EvalContext::new(10.0, &props));
        assert_eq!(s.width, 3.0);
        assert_eq!(s.cap, LineCap::Round);
        assert_eq!(s.dasharray, vec![2.0, 1.0]);
        assert_eq!(s.color.to_rgba8(), [255, 0, 0, 255]);
        assert!(style.layers[1].accepts(&EvalContext::new(10.0, &props)));
        let tunnel = [("class", "primary"), ("tunnel", "yes")];
        assert!(!style.layers[1].accepts(&EvalContext::new(10.0, &tunnel)));

        let LayerKind::Symbol(sym) = &style.layers[2].kind else {
            panic!()
        };
        let named = [("name", "Main St")];
        let r = sym.resolve(&EvalContext::new(10.0, &named));
        assert_eq!(r.text, "Main St");
        assert_eq!(r.placement, SymbolPlacement::Line);
        assert_eq!(r.size, 12.0);

        // Parsing then writing then parsing again is stable.
        let again = Style::from_json(&style.to_json()).unwrap();
        assert_eq!(again, style);
    }

    #[test]
    fn style_keys_that_do_not_affect_drawing_are_ignored() {
        let mut d = doc(json!([]));
        d.as_object_mut().unwrap().extend(
            json!({
                "id": "x", "sprite": "https://x/sprite", "transition": {"duration": 300},
                "light": {"anchor": "viewport"}, "metadata": {"a": 1},
                "center": [1.0, 2.0], "zoom": 3, "bearing": 0, "pitch": 0,
                "glyphs": "https://x/{fontstack}/{range}.pbf",
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        assert!(Style::from_value(&d).is_ok());
        // Ones that change the look still fail loudly.
        for (k, v) in [
            ("bearing", json!(30)),
            ("projection", json!({"type": "globe"})),
            ("terrain", json!({})),
        ] {
            let mut d = doc(json!([]));
            d.as_object_mut().unwrap().insert(k.into(), v);
            assert!(
                matches!(Style::from_value(&d), Err(StyleError::Unsupported { .. })),
                "{k}"
            );
        }
    }

    #[test]
    fn unsupported_constructs_are_errors_naming_the_construct() {
        let cases = [
            (
                json!([{"id": "r", "type": "raster", "source": "s"}]),
                "raster",
            ),
            (
                json!([{"id": "e", "type": "fill-extrusion", "source": "s", "source-layer": "building"}]),
                "fill-extrusion",
            ),
            (
                layer(json!({"type": "fill", "paint": {"fill-pattern": "x"}})),
                "fill-pattern",
            ),
            (
                layer(json!({"type": "line", "paint": {"line-gradient": []}})),
                "line-gradient",
            ),
            (
                layer(json!({"type": "line", "layout": {"line-miter-limit": 2}})),
                "line-miter-limit",
            ),
            (
                layer(json!({"type": "symbol", "layout": {"icon-image": "x"}})),
                "icon-image",
            ),
            (
                layer(json!({"type": "fill", "paint": {"fill-color": ["concat", "a", "b"]}})),
                "concat",
            ),
            (
                layer(json!({"type": "fill", "filter": ["==", "$type", "Polygon"]})),
                "$type",
            ),
            (
                layer(json!({"type": "symbol", "layout": {"text-field": "{a} {b}"}})),
                "{a} {b}",
            ),
            (layer(json!({"type": "fill", "ref": "other"})), "ref"),
        ];
        for (layers, construct) in cases {
            let layers = if layers.is_array() {
                layers
            } else {
                json!([layers])
            };
            let err = Style::from_value(&doc(layers)).expect_err(construct);
            assert_eq!(err.construct(), Some(construct), "{err}");
            assert!(err.to_string().contains(construct), "{err}");
        }
    }

    #[test]
    fn unsupported_source_and_style_properties_are_errors() {
        let mut d = doc(json!([]));
        d["sources"]["s"] = json!({"type": "raster", "tiles": ["x"]});
        assert_eq!(
            Style::from_value(&d).unwrap_err().construct(),
            Some("raster")
        );
        let mut d = doc(json!([]));
        d["terrain"] = json!({"source": "dem"});
        assert_eq!(
            Style::from_value(&d).unwrap_err().construct(),
            Some("terrain")
        );
        let mut d = doc(json!([]));
        d["pitch"] = json!(30);
        assert!(Style::from_value(&d).is_err());
    }

    fn lenient(d: &Json) -> (Style, Vec<StyleWarning>) {
        Style::from_value_lenient(d).expect("lenient parse")
    }

    fn ids(style: &Style) -> Vec<&str> {
        style.layers.iter().map(|l| l.id.as_str()).collect()
    }

    #[test]
    fn lenient_parse_skips_each_kind_of_unsupported_construct() {
        let mut d = doc(json!([
            {"id": "ok", "type": "fill", "source": "s", "source-layer": "water",
             "paint": {"fill-color": "#112233"}},
            {"id": "raster", "type": "raster", "source": "s"},
            {"id": "ext", "type": "fill-extrusion", "source": "s", "source-layer": "building"},
            {"id": "props", "type": "fill", "source": "s", "source-layer": "water",
             "ref": "x",
             "paint": {"fill-color": "#ffffff", "fill-outline-color": "#000000",
                       "fill-opacity": ["concat", "a", "b"]}},
            {"id": "line", "type": "line", "source": "s", "source-layer": "highway",
             "layout": {"line-miter-limit": 2, "line-cap": "round"},
             "paint": {"line-blur": 1, "line-width": 2}},
            {"id": "filtered", "type": "fill", "source": "s", "source-layer": "water",
             "filter": ["==", "$type", "Polygon"]},
            {"id": "tokens", "type": "symbol", "source": "s", "source-layer": "place",
             "layout": {"text-field": "{a} {b}"}},
            {"id": "format", "type": "symbol", "source": "s", "source-layer": "place",
             "layout": {"text-field": ["format", "a"]}},
            {"id": "sym", "type": "symbol", "source": "s", "source-layer": "place",
             "layout": {"text-field": "{name}", "text-max-width": 8, "icon-image": "x",
                        "text-size": {"property": "p", "stops": [[1, 2]]}},
             "paint": {"text-color": "#000000", "icon-color": "#fff"}},
            {"id": "on-dem", "type": "fill", "source": "dem", "source-layer": "x"},
        ]));
        d["sources"]["dem"] = json!({"type": "raster-dem", "url": "x"});
        d["sources"]["s"]["promoteId"] = json!("id");
        d["terrain"] = json!({"source": "dem"});
        d["pitch"] = json!(30);
        d["bearing"] = json!(10);
        let (style, warnings) = lenient(&d);

        // Whole layers dropped: type, filter, text-field, dropped source.
        assert_eq!(ids(&style), ["ok", "props", "line", "sym"]);
        // Everything else is kept, minus the offending property.
        let Some(LayerKind::Fill(props)) = style.layer("props").map(|l| &l.kind) else {
            panic!("fill layer");
        };
        assert!(props.color.is_some() && props.opacity.is_none());
        let Some(LayerKind::Line(line)) = style.layer("line").map(|l| &l.kind) else {
            panic!("line layer");
        };
        assert!(line.cap.is_some() && line.width.is_some());
        let Some(LayerKind::Symbol(sym)) = style.layer("sym").map(|l| &l.kind) else {
            panic!("symbol layer");
        };
        assert!(sym.text_field.is_some() && sym.text_color.is_some() && sym.text_size.is_none());
        // Unsupported sources are dropped, unsupported source keys removed.
        assert!(style.sources.get("dem").is_none());
        assert!(style.sources["s"].get("promoteId").is_none());

        // Warnings inside a layer name it; top-level ones do not.
        let layer_of = |construct: &str| {
            warnings
                .iter()
                .find(|w| w.error.construct() == Some(construct))
                .map(|w| w.layer.as_deref())
        };
        assert_eq!(layer_of("concat"), Some(Some("props")));
        assert_eq!(layer_of("line-blur"), Some(Some("line")));
        assert_eq!(layer_of("raster"), Some(Some("raster")));
        assert_eq!(layer_of("terrain"), Some(None));
        let concat = warnings
            .iter()
            .find(|w| w.error.construct() == Some("concat"))
            .expect("warning");
        assert!(concat.to_string().ends_with("(layer `props`)"), "{concat}");

        let mut got: Vec<&str> = warnings
            .iter()
            .filter_map(|w| w.error.construct())
            .collect();
        got.sort_unstable();
        let mut want = [
            "terrain",
            "non-zero pitch",
            "non-zero bearing",
            "raster-dem",
            "promoteId",
            "raster",
            "fill-extrusion",
            "ref",
            "fill-outline-color",
            "concat",
            "line-miter-limit",
            "line-blur",
            "$type",
            "{a} {b}",
            "format",
            "text-max-width",
            "icon-image",
            "property function",
            "icon-color",
            "dem",
        ];
        want.sort_unstable();
        assert_eq!(got, want, "{warnings:#?}");
        assert_eq!(warnings.len(), want.len(), "no warning lacks a construct");
        // Warnings carry the JSON path.
        assert!(warnings.iter().any(|w| {
            w.to_string()
                .starts_with("layers[3].paint.fill-outline-color:")
        }));
    }

    #[test]
    fn lenient_parse_still_fails_on_malformed_input() {
        let bad = [
            doc(json!([{"id": "l", "type": "bogus", "source": "s"}])),
            doc(json!([layer(
                json!({"type": "fill", "paint": {"fill-color": "nope"}})
            )])),
            doc(json!([layer(json!({"type": "fill", "filter": ["=="]}))])),
            doc(json!([
                layer(json!({"type": "fill"})),
                layer(json!({"type": "fill"}))
            ])),
            doc(json!([layer(json!({"type": "fill", "source": "missing"}))])),
            json!({"version": 7, "layers": []}),
            json!({"layers": []}),
        ];
        for d in bad {
            assert!(Style::from_value(&d).is_err());
            let err = Style::from_value_lenient(&d).expect_err(&d.to_string());
            assert!(!matches!(err, StyleError::Unsupported { .. }), "{err}");
        }
        assert!(matches!(
            Style::from_json_lenient("{"),
            Err(StyleError::Json(_))
        ));
    }

    #[test]
    fn lenient_parse_of_a_supported_style_matches_the_strict_parse() {
        let text = crate::default_style().to_json();
        let strict = Style::from_json(&text).unwrap();
        let (style, warnings) = Style::from_json_lenient(&text).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(style.to_value(), strict.to_value());
    }

    #[test]
    fn invalid_colors_report_their_path() {
        let err = Style::from_value(&doc(json!([layer(json!({
            "type": "fill", "paint": {"fill-color": "bluish"}
        }))])))
        .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("layers[0].paint.fill-color") && text.contains("bluish"),
            "{text}"
        );
    }

    #[test]
    fn structural_errors() {
        assert!(Style::from_json("not json").is_err());
        assert!(Style::from_value(&json!({"layers": []})).is_err()); // no version
        let mut d = doc(json!([
            layer(json!({"type": "fill"})),
            layer(json!({"type": "fill"}))
        ]));
        assert!(
            Style::from_value(&d)
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
        d["layers"] = json!([{"id": "a", "type": "fill", "source": "nope", "source-layer": "x"}]);
        assert!(
            Style::from_value(&d)
                .unwrap_err()
                .to_string()
                .contains("unknown source")
        );
        d["layers"] = json!([{"id": "a", "type": "fill", "source": "s"}]);
        assert!(
            Style::from_value(&d)
                .unwrap_err()
                .to_string()
                .contains("source-layer")
        );
    }

    #[test]
    fn circle_opacity_and_stroke_opacity_are_independent() {
        let style = Style::from_value(&doc(json!([layer(json!({
            "type": "circle",
            "paint": {
                "circle-color": "#ff0000",
                "circle-opacity": 0,
                "circle-stroke-color": "#0000ff",
                "circle-stroke-width": 2,
                "circle-stroke-opacity": 0.5,
            }
        }))])))
        .unwrap();
        let LayerKind::Circle(c) = &style.layers[0].kind else {
            panic!()
        };
        let s = c.resolve(&EvalContext::at_zoom(10.0));
        assert_eq!(s.color.a, 0.0, "hollow");
        assert_eq!(
            s.stroke_color.a, 0.5,
            "circle-opacity does not dim the stroke"
        );
        // Unset, the stroke is opaque whatever circle-opacity says.
        let mut c = c.clone();
        c.stroke_opacity = None;
        assert_eq!(c.resolve(&EvalContext::at_zoom(10.0)).stroke_color.a, 1.0);
        assert_eq!(Style::from_json(&style.to_json()).unwrap(), style);
    }

    #[test]
    fn zoom_range_and_visibility() {
        let l = Layer::new("x", LayerKind::Fill(FillLayer::default()))
            .zoom_range(Some(5.0), Some(10.0));
        assert!(
            !l.is_active_at(4.9)
                && l.is_active_at(5.0)
                && l.is_active_at(9.9)
                && !l.is_active_at(10.0)
        );
        let style = Style::from_value(&doc(json!([layer(json!({
            "type": "fill", "layout": {"visibility": "none"}
        }))])))
        .unwrap();
        assert!(!style.layers[0].is_active_at(5.0));
        assert_eq!(Style::from_json(&style.to_json()).unwrap(), style);
    }
}
