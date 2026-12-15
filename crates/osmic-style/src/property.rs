//! Typed layout/paint properties: a constant or an expression.

use std::sync::Arc;

use osmic_core::Color;
use serde_json::Value as Json;

use crate::error::StyleError;
use crate::expr::{Expr, is_expression};
use crate::value::{EvalContext, Value, ValueRef, number_json};

mod sealed {
    pub trait Sealed {}
}

/// A Rust type a style property can hold.
///
/// Sealed: it is implemented for the types the style spec defines
/// properties of, and cannot be implemented outside this crate.
pub trait PropertyValue: sealed::Sealed + Sized + Clone + PartialEq + std::fmt::Debug {
    /// Name used in error messages.
    const TYPE_NAME: &'static str;

    /// Whether values blend between zoom stops (numbers and colors); otherwise a legacy zoom function steps between them.
    const INTERPOLATABLE: bool = false;

    /// Read the constant (non-expression) JSON form.
    fn from_json(json: &Json) -> Result<Self, String>;

    /// Write the constant JSON form.
    fn to_json(&self) -> Json;

    /// Convert an expression result; `None` falls back to the default.
    fn from_value(value: ValueRef<'_>) -> Option<Self>;

    /// Parse-time validation/coercion of an expression of this type.
    fn prepare(_expr: &mut Expr) -> Result<(), String> {
        Ok(())
    }
}

/// A property value: constant, or an expression evaluated per feature and
/// zoom.
#[derive(Debug, Clone, PartialEq)]
pub enum Property<T> {
    /// A constant value.
    Constant(T),
    /// An expression evaluated per feature and zoom.
    Expr(Expr),
}

impl<T: PropertyValue> Property<T> {
    /// Parse a property value from JSON found at `path`.
    pub fn parse(json: &Json, path: &str) -> Result<Self, StyleError> {
        if is_expression(json) {
            let mut expr = Expr::parse_at(json, path)?;
            T::prepare(&mut expr).map_err(|m| StyleError::invalid(path, m))?;
            Ok(Self::Expr(expr))
        } else if let Some(expr_json) = legacy_zoom_function::<T>(json, path)? {
            let mut expr = Expr::parse_at(&expr_json, path)?;
            T::prepare(&mut expr).map_err(|m| StyleError::invalid(path, m))?;
            Ok(Self::Expr(expr))
        } else {
            T::from_json(json)
                .map(Self::Constant)
                .map_err(|m| StyleError::invalid(path, format!("expected {}: {m}", T::TYPE_NAME)))
        }
    }

    /// Serialise to JSON.
    pub fn to_json(&self) -> Json {
        match self {
            Self::Constant(c) => c.to_json(),
            Self::Expr(e) => e.to_json(),
        }
    }

    /// Evaluate; a failing expression yields `default`, as in MapLibre.
    pub fn evaluate(&self, ctx: &EvalContext<'_>, default: &T) -> T {
        match self {
            Self::Constant(c) => c.clone(),
            Self::Expr(e) => e
                .eval(ctx)
                .ok()
                .and_then(|v| T::from_value(v.view()))
                .unwrap_or_else(|| default.clone()),
        }
    }

    /// Whether the value can differ between features.
    pub fn depends_on_feature(&self) -> bool {
        matches!(self, Self::Expr(e) if e.depends_on_feature())
    }

    /// Whether the value can differ between zoom levels.
    pub fn depends_on_zoom(&self) -> bool {
        matches!(self, Self::Expr(e) if e.depends_on_zoom())
    }
}

/// Convert a legacy (pre-expression) zoom function such as
/// `{"base": 1.4, "stops": [[10, 1], [20, 5]]}` to the equivalent
/// `interpolate` (numbers and colors: exponential, `base`
/// defaulting to 1) or `step` (everything else: "interval") expression.
///
/// `Ok(None)` if `json` is not a function object. Property, categorical,
/// identity and composite functions, and non-RGB color spaces, are
/// reported as unsupported.
fn legacy_zoom_function<T: PropertyValue>(
    json: &Json,
    path: &str,
) -> Result<Option<Json>, StyleError> {
    const KEYS: [&str; 6] = ["stops", "base", "property", "type", "default", "colorSpace"];
    let Some(obj) = json
        .as_object()
        .filter(|o| KEYS.iter().any(|k| o.contains_key(*k)))
    else {
        return Ok(None);
    };
    let unsupported = |what: &str| StyleError::unsupported(path, "legacy function", what);
    if obj.contains_key("property") {
        return Err(unsupported("property function"));
    }
    if obj.contains_key("colorSpace") {
        return Err(unsupported("function color space"));
    }
    let kind = match obj.get("type").map(|t| t.as_str()) {
        None => None,
        Some(Some(t @ ("exponential" | "interval"))) => Some(t),
        Some(Some(t @ ("categorical" | "identity"))) => {
            return Err(unsupported(&format!("{t} function")));
        }
        Some(_) => return Err(StyleError::invalid(path, "unknown function type")),
    };
    let stops = obj
        .get("stops")
        .and_then(Json::as_array)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| StyleError::invalid(path, "a function needs a non-empty `stops` array"))?;
    let mut pairs = Vec::with_capacity(stops.len());
    for stop in stops {
        match stop.as_array().map(Vec::as_slice) {
            Some([z, out]) if z.is_number() => pairs.push((z, out)),
            Some([z, _]) if z.is_object() => return Err(unsupported("composite function")),
            _ => {
                return Err(StyleError::invalid(path, "each stop must be [zoom, value]"));
            }
        }
    }
    // Array outputs are literals, not expressions.
    let out = |v: &Json| match v {
        Json::Array(_) => Json::Array(vec!["literal".into(), v.clone()]),
        other => other.clone(),
    };
    let exponential = match kind {
        Some("exponential") if !T::INTERPOLATABLE => {
            return Err(StyleError::invalid(
                path,
                format!("{} values cannot be interpolated", T::TYPE_NAME),
            ));
        }
        Some(k) => k == "exponential",
        None => T::INTERPOLATABLE,
    };
    let zoom = Json::Array(vec!["zoom".into()]);
    let mut expr: Vec<Json> = Vec::with_capacity(2 * pairs.len() + 3);
    if exponential {
        let base = match obj.get("base") {
            None => 1.0,
            Some(b) => b
                .as_f64()
                .ok_or_else(|| StyleError::invalid(path, "`base` must be a number"))?,
        };
        let curve = if base == 1.0 {
            Json::Array(vec!["linear".into()])
        } else {
            Json::Array(vec!["exponential".into(), number_json(base)])
        };
        expr.extend(["interpolate".into(), curve, zoom]);
        for (z, v) in pairs {
            expr.extend([z.clone(), out(v)]);
        }
    } else {
        // The first stop's value also applies below its zoom.
        expr.extend(["step".into(), zoom, out(pairs[0].1)]);
        for (z, v) in &pairs[1..] {
            expr.extend([(*z).clone(), out(v)]);
        }
    }
    Ok(Some(Json::Array(expr)))
}

/// Evaluate an optional property, falling back to `default` when unset.
pub(crate) fn eval_or<T: PropertyValue>(
    p: &Option<Property<T>>,
    ctx: &EvalContext<'_>,
    default: T,
) -> T {
    match p {
        Some(p) => p.evaluate(ctx, &default),
        None => default,
    }
}

impl sealed::Sealed for f64 {}

impl PropertyValue for f64 {
    const INTERPOLATABLE: bool = true;
    const TYPE_NAME: &'static str = "number";

    fn from_json(json: &Json) -> Result<Self, String> {
        json.as_f64().ok_or_else(|| format!("found {json}"))
    }

    fn to_json(&self) -> Json {
        number_json(*self)
    }

    /// Non-finite results (for example from interpolating between infinite
    /// outputs) are rejected, so the property falls back to its default.
    fn from_value(value: ValueRef<'_>) -> Option<Self> {
        match value {
            ValueRef::Number(n) if n.is_finite() => Some(n),
            _ => None,
        }
    }
}

impl sealed::Sealed for bool {}

impl PropertyValue for bool {
    const TYPE_NAME: &'static str = "boolean";

    fn from_json(json: &Json) -> Result<Self, String> {
        json.as_bool().ok_or_else(|| format!("found {json}"))
    }

    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }

    fn from_value(value: ValueRef<'_>) -> Option<Self> {
        match value {
            ValueRef::Bool(b) => Some(b),
            _ => None,
        }
    }
}

impl sealed::Sealed for String {}

impl PropertyValue for String {
    const TYPE_NAME: &'static str = "string";

    fn from_json(json: &Json) -> Result<Self, String> {
        json.as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("found {json}"))
    }

    fn to_json(&self) -> Json {
        Json::String(self.clone())
    }

    fn from_value(value: ValueRef<'_>) -> Option<Self> {
        match value {
            ValueRef::Null | ValueRef::Array(_) => None,
            other => Some(other.stringify()),
        }
    }
}

impl sealed::Sealed for Color {}

impl PropertyValue for Color {
    const INTERPOLATABLE: bool = true;
    const TYPE_NAME: &'static str = "color";

    fn from_json(json: &Json) -> Result<Self, String> {
        let s = json.as_str().ok_or_else(|| format!("found {json}"))?;
        Color::parse(s).map_err(|e| e.to_string())
    }

    fn to_json(&self) -> Json {
        Json::String(self.to_css())
    }

    fn from_value(value: ValueRef<'_>) -> Option<Self> {
        value.to_color().ok()
    }

    /// Colors appear in expressions as strings; resolve them now so an
    /// invalid color is a parse error rather than a silent default.
    fn prepare(expr: &mut Expr) -> Result<(), String> {
        expr.visit_output_literals(&mut |v| match v {
            Value::String(s) => {
                *v = Value::Color(Color::parse(s).map_err(|e| e.to_string())?);
                Ok(())
            }
            Value::Color(_) => Ok(()),
            other => Err(format!("expected a color, found {}", other.type_name())),
        })
    }
}

impl sealed::Sealed for Vec<f64> {}

impl PropertyValue for Vec<f64> {
    const TYPE_NAME: &'static str = "array of numbers";

    fn from_json(json: &Json) -> Result<Self, String> {
        json.as_array()
            .ok_or_else(|| format!("found {json}"))?
            .iter()
            .map(|v| v.as_f64().ok_or_else(|| format!("found {v}")))
            .collect()
    }

    fn to_json(&self) -> Json {
        Json::Array(self.iter().map(|n| number_json(*n)).collect())
    }

    fn from_value(value: ValueRef<'_>) -> Option<Self> {
        match value {
            ValueRef::Array(items) => items
                .iter()
                .map(|v| match v {
                    Value::Number(n) if n.is_finite() => Some(*n),
                    _ => None,
                })
                .collect(),
            _ => None,
        }
    }
}

/// A list of strings (`text-font`). Shared, so evaluating a constant
/// property is a reference-count increment rather than a deep copy.
impl sealed::Sealed for Arc<[String]> {}

impl PropertyValue for Arc<[String]> {
    const TYPE_NAME: &'static str = "array of strings";

    fn from_json(json: &Json) -> Result<Self, String> {
        json.as_array()
            .ok_or_else(|| format!("found {json}"))?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("found {v}"))
            })
            .collect()
    }

    fn to_json(&self) -> Json {
        Json::Array(self.iter().cloned().map(Json::String).collect())
    }

    fn from_value(value: ValueRef<'_>) -> Option<Self> {
        match value {
            ValueRef::Array(items) => items
                .iter()
                .map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => None,
        }
    }
}

macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// The style-spec spelling.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            /// Parse the style-spec spelling.
            pub fn from_name(s: &str) -> Option<Self> {
                match s { $($text => Some(Self::$variant),)+ _ => None }
            }
        }

        impl sealed::Sealed for $name {}

        impl PropertyValue for $name {
            const TYPE_NAME: &'static str = stringify!($name);

            fn from_json(json: &Json) -> Result<Self, String> {
                let s = json.as_str().ok_or_else(|| format!("found {json}"))?;
                Self::from_name(s).ok_or_else(|| format!("unknown value `{s}`"))
            }

            fn to_json(&self) -> Json {
                Json::String(self.as_str().to_string())
            }

            fn from_value(value: ValueRef<'_>) -> Option<Self> {
                match value {
                    ValueRef::String(s) => Self::from_name(s),
                    _ => None,
                }
            }
        }
    };
}

string_enum! {
    /// `line-cap`.
    LineCap {
        /// The line stops square at its end point.
        Butt => "butt",
        /// A semicircle past the end point.
        Round => "round",
        /// A half-square past the end point.
        Square => "square",
    }
}

string_enum! {
    /// `line-join`.
    LineJoin {
        /// The corner is cut flat.
        Bevel => "bevel",
        /// The corner is rounded.
        Round => "round",
        /// The edges are extended to a point (beveled past the miter
        /// limit, 2).
        Miter => "miter",
    }
}

string_enum! {
    /// `symbol-placement`.
    SymbolPlacement {
        /// One label at the feature's anchor point.
        Point => "point",
        /// Labels follow the line geometry.
        Line => "line",
        /// A single label following the line, centred on its middle.
        LineCenter => "line-center",
    }
}

string_enum! {
    /// `text-anchor`: which part of the text sits on the anchor point.
    TextAnchor {
        /// The centre of the text.
        Center => "center",
        /// The middle of the left edge.
        Left => "left",
        /// The middle of the right edge.
        Right => "right",
        /// The middle of the top edge.
        Top => "top",
        /// The middle of the bottom edge.
        Bottom => "bottom",
        /// The top-left corner.
        TopLeft => "top-left",
        /// The top-right corner.
        TopRight => "top-right",
        /// The bottom-left corner.
        BottomLeft => "bottom-left",
        /// The bottom-right corner.
        BottomRight => "bottom-right",
    }
}

impl TextAnchor {
    /// The point of the text box (`[0,0]` top-left, `[1,1]` bottom-right)
    /// that is placed on the anchor.
    pub const fn fraction(self) -> [f32; 2] {
        match self {
            Self::Center => [0.5, 0.5],
            Self::Left => [0.0, 0.5],
            Self::Right => [1.0, 0.5],
            Self::Top => [0.5, 0.0],
            Self::Bottom => [0.5, 1.0],
            Self::TopLeft => [0.0, 0.0],
            Self::TopRight => [1.0, 0.0],
            Self::BottomLeft => [0.0, 1.0],
            Self::BottomRight => [1.0, 1.0],
        }
    }
}

string_enum! {
    /// `text-transform`.
    TextTransform {
        /// The text as given.
        None => "none",
        /// Upper case.
        Uppercase => "uppercase",
        /// Lower case.
        Lowercase => "lowercase",
    }
}

impl TextTransform {
    /// Apply the transform to `text`.
    pub fn apply(self, text: &str) -> String {
        match self {
            Self::None => text.to_string(),
            Self::Uppercase => text.to_uppercase(),
            Self::Lowercase => text.to_lowercase(),
        }
    }
}

string_enum! {
    /// `text-rotation-alignment`.
    ///
    /// osmic renders without bearing, so `Map` and `Viewport` only differ
    /// for line placement: `Map` (and `Auto`) rotate glyphs along the line,
    /// `Viewport` keeps the text horizontal.
    Alignment {
        /// Aligned with the map (along the line for line placement).
        Map => "map",
        /// Aligned with the screen: horizontal.
        Viewport => "viewport",
        /// `Map` for line placement, `Viewport` for point placement.
        Auto => "auto",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn constant_and_expression_forms() {
        let p = Property::<f64>::parse(&json!(3), "p").unwrap();
        assert_eq!(p, Property::Constant(3.0));
        let p = Property::<f64>::parse(&json!(["zoom"]), "p").unwrap();
        assert!(matches!(p, Property::Expr(_)));
        assert!(Property::<f64>::parse(&json!("x"), "p").is_err());
    }

    #[test]
    fn legacy_zoom_functions_become_interpolate_and_step() {
        let at = |z| EvalContext::at_zoom(z);
        let p = Property::<f64>::parse(&json!({"stops": [[10, 1], [20, 5]]}), "p").unwrap();
        assert_eq!(p.evaluate(&at(15.0), &0.0), 3.0);
        assert_eq!(p.evaluate(&at(5.0), &0.0), 1.0);
        assert_eq!(p.evaluate(&at(25.0), &0.0), 5.0);
        let p =
            Property::<f64>::parse(&json!({"base": 2, "stops": [[10, 0], [11, 8]]}), "p").unwrap();
        let exp = p.evaluate(&at(10.5), &-1.0);
        assert!((exp - 8.0 * (2f64.sqrt() - 1.0)).abs() < 1e-9, "{exp}");
        let p = Property::<Color>::parse(&json!({"stops": [[0, "#000000"], [10, "#ffffff"]]}), "p")
            .unwrap();
        assert_eq!(p.evaluate(&at(10.0), &Color::BLACK).to_rgba8(), [255; 4]);
        let p = Property::<Vec<f64>>::parse(&json!({"stops": [[0, [1, 2]], [10, [3, 4]]]}), "p")
            .unwrap();
        // Arrays, enums and strings step ("interval").
        assert_eq!(p.evaluate(&at(5.0), &vec![]), vec![1.0, 2.0]);
        assert_eq!(p.evaluate(&at(10.0), &vec![]), vec![3.0, 4.0]);
        let p = Property::<LineCap>::parse(&json!({"stops": [[0, "butt"], [10, "round"]]}), "p")
            .unwrap();
        assert_eq!(p.evaluate(&at(9.9), &LineCap::Square), LineCap::Butt);
        assert_eq!(p.evaluate(&at(10.0), &LineCap::Square), LineCap::Round);
        // The parsed form survives a JSON round trip.
        assert_eq!(
            Property::<f64>::parse(&p_json(&json!({"stops": [[1, 2]]})), "p").unwrap(),
            Property::<f64>::parse(&json!({"stops": [[1, 2]]}), "p").unwrap()
        );
    }

    fn p_json(j: &Json) -> Json {
        Property::<f64>::parse(j, "p").unwrap().to_json()
    }

    #[test]
    fn legacy_property_functions_are_unsupported_not_invalid() {
        for f in [
            json!({"property": "height", "stops": [[0, 1], [10, 2]]}),
            json!({"type": "categorical", "property": "c", "stops": [["a", 1]]}),
            json!({"stops": [[{"zoom": 1, "value": 2}, 3]]}),
        ] {
            let err = Property::<f64>::parse(&f, "paint.x").unwrap_err();
            assert!(matches!(err, StyleError::Unsupported { .. }), "{err}");
            assert!(err.to_string().contains("paint.x"), "{err}");
        }
        let err = Property::<f64>::parse(&json!({"stops": []}), "p").unwrap_err();
        assert!(matches!(err, StyleError::Invalid { .. }), "{err}");
        let err = Property::<f64>::parse(&json!({"foo": 1}), "p").unwrap_err();
        assert!(err.to_string().contains("expected number"), "{err}");
    }

    #[test]
    fn invalid_color_is_a_parse_error() {
        let err = Property::<Color>::parse(&json!("not-a-color"), "paint.fill-color").unwrap_err();
        assert!(err.to_string().contains("paint.fill-color"), "{err}");
        let err = Property::<Color>::parse(
            &json!(["match", ["get", "c"], "a", "#fff", "bogus"]),
            "paint.fill-color",
        )
        .unwrap_err();
        assert!(err.to_string().contains("bogus"), "{err}");
    }

    #[test]
    fn expression_colors_are_resolved_at_parse_time() {
        let p = Property::<Color>::parse(
            &json!([
                "match",
                ["get", "c"],
                "a",
                "rgb(255,0,0)",
                "hsl(120,100%,50%)"
            ]),
            "p",
        )
        .unwrap();
        let ctx_props = [("c", "a")];
        let ctx = EvalContext::new(0.0, &ctx_props);
        assert_eq!(p.evaluate(&ctx, &Color::BLACK).to_rgba8(), [255, 0, 0, 255]);
        let ctx_props = [("c", "zzz")];
        let ctx = EvalContext::new(0.0, &ctx_props);
        assert_eq!(p.evaluate(&ctx, &Color::BLACK).to_rgba8(), [0, 255, 0, 255]);
    }

    #[test]
    fn failing_expression_uses_default() {
        let p = Property::<f64>::parse(&json!(["to-number", ["get", "x"]]), "p").unwrap();
        assert_eq!(p.evaluate(&EvalContext::at_zoom(0.0), &2.5), 0.0);
        let p = Property::<f64>::parse(&json!(["<", ["get", "x"], 1]), "p").unwrap();
        // A boolean result is not a number: default.
        assert_eq!(p.evaluate(&EvalContext::at_zoom(0.0), &2.5), 2.5);
    }

    #[test]
    fn arrays_distinguish_constants_from_expressions() {
        let p = Property::<Arc<[String]>>::parse(&json!(["Open Sans Regular"]), "p").unwrap();
        assert_eq!(
            p,
            Property::Constant(Arc::from(["Open Sans Regular".to_string()]))
        );
        let p = Property::<Vec<f64>>::parse(&json!([4, 2]), "p").unwrap();
        assert_eq!(p, Property::Constant(vec![4.0, 2.0]));
    }

    #[test]
    fn enums_round_trip() {
        for a in [LineCap::Butt, LineCap::Round, LineCap::Square] {
            assert_eq!(LineCap::from_name(a.as_str()), Some(a));
        }
        assert!(Property::<LineCap>::parse(&json!("flat"), "p").is_err());
    }
}
