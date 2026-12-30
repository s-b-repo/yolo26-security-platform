use chrono::{DateTime, Timelike, Utc};
use serde_json::Value;

use crate::types::{RuleCondition, RuleField, RuleOp, ZonePolygon, ZoneType};

/// Result of resolving a normalized `(x, y)` point against a camera's configured zones.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ZoneMatch {
    pub name: Option<String>,
    pub zone_type: Option<ZoneType>,
}

/// Zero-allocation borrowed result of resolving a normalized `(x, y)` point against zones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ZoneMatchRef<'a> {
    pub name: Option<&'a str>,
    pub zone_type: Option<ZoneType>,
}

/// Subject attributes evaluated against a [`RuleCondition`].
#[derive(Debug, Clone)]
pub struct ConditionSubject<'a> {
    pub object_type: &'a str,
    pub confidence: f64,
    pub frames_confirmed: u32,
    pub associated_person: Option<i64>,
    pub zone_type: Option<ZoneType>,
    pub zone_name: Option<&'a str>,
}

/// Ray-casting point-in-polygon check for normalized `[0, 1]` coordinates.
///
/// Mirrors `pointInPolygon` in `src/lib/engine.ts`.
pub fn point_in_polygon(px: f64, py: f64, polygon: &[[f64; 2]]) -> bool {
    let len = polygon.len();
    if len < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = len - 1;
    for i in 0..len {
        let [xi, yi] = polygon[i];
        let [xj, yj] = polygon[j];
        if (yi > py) != (yj > py) && px < ((xj - xi) * (py - yi)) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Evaluates all camera zone polygons at `(cx, cy)` without heap allocations,
/// with priority `restricted > flow > public`.
pub fn evaluate_zone_ref<'a>(zones: &'a [ZonePolygon], cx: f64, cy: f64) -> ZoneMatchRef<'a> {
    let mut matched_name: Option<&'a str> = None;
    let mut matched_type: Option<ZoneType> = None;

    for zone in zones {
        if !point_in_polygon(cx, cy, &zone.polygon) {
            continue;
        }
        if zone.zone_type == ZoneType::Restricted {
            matched_name = Some(zone.name.as_str());
            matched_type = Some(ZoneType::Restricted);
            break;
        }
        if matched_type.is_none() || matched_type == Some(ZoneType::Public) {
            matched_name = Some(zone.name.as_str());
            matched_type = Some(zone.zone_type);
        }
    }

    ZoneMatchRef {
        name: matched_name,
        zone_type: matched_type,
    }
}

/// Evaluates all camera zone polygons at `(cx, cy)` with priority `restricted > flow > public`.
///
/// Mirrors `evaluateZone` in `src/lib/engine.ts`:
/// - First matching `restricted` zone wins immediately.
/// - Otherwise a matching `flow` zone takes precedence over any `public` zone.
/// - Otherwise a matching `public` zone is returned.
pub fn evaluate_zone(zones: &[ZonePolygon], cx: f64, cy: f64) -> ZoneMatch {
    let m = evaluate_zone_ref(zones, cx, cy);
    ZoneMatch {
        name: m.name.map(ToString::to_string),
        zone_type: m.zone_type,
    }
}

/// Pre-parsed condition operand avoiding repeated `serde_json::Value` inspection and heap
/// allocations during hot-path rule evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledValue {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    StrList(Vec<String>),
    Unsupported,
}

/// Pre-parsed [`RuleCondition`] cached inside [`crate::engine::ObservationAccumulator`].
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledCondition {
    pub field: RuleField,
    pub op: RuleOp,
    pub value: CompiledValue,
}

impl CompiledCondition {
    pub fn from_rule_condition(cond: &RuleCondition) -> Self {
        let value = match &cond.value {
            Value::Null => CompiledValue::Null,
            Value::Bool(b) => CompiledValue::Bool(*b),
            Value::Number(n) => match n.as_f64() {
                Some(f) => CompiledValue::Num(f),
                None => CompiledValue::Unsupported,
            },
            Value::String(s) => CompiledValue::Str(s.clone()),
            Value::Array(items) => CompiledValue::StrList(
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect(),
            ),
            Value::Object(_) => CompiledValue::Unsupported,
        };
        Self {
            field: cond.field,
            op: cond.op,
            value,
        }
    }
}

#[derive(Debug, Clone)]
enum FieldValue<'a> {
    Str(&'a str),
    Num(f64),
    Bool(bool),
    Null,
}

impl<'a> FieldValue<'a> {
    fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    fn to_js_string(&self) -> String {
        match self {
            Self::Str(s) => (*s).to_string(),
            Self::Num(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    n.to_string()
                }
            }
            Self::Bool(b) => b.to_string(),
            Self::Null => "null".to_string(),
        }
    }

    fn strict_eq(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Str(s), Value::String(v)) => *s == v.as_str(),
            (Self::Num(n), Value::Number(v)) => v.as_f64().is_some_and(|rhs| *n == rhs),
            (Self::Bool(b), Value::Bool(v)) => *b == *v,
            (Self::Null, Value::Null) => true,
            _ => false,
        }
    }

    fn strict_eq_compiled(&self, value: &CompiledValue) -> bool {
        match (self, value) {
            (Self::Str(s), CompiledValue::Str(v)) => *s == v.as_str(),
            (Self::Num(n), CompiledValue::Num(rhs)) => *n == *rhs,
            (Self::Bool(b), CompiledValue::Bool(v)) => *b == *v,
            (Self::Null, CompiledValue::Null) => true,
            _ => false,
        }
    }

    fn in_str_list(&self, list: &[String]) -> bool {
        match self {
            Self::Str(s) => list.iter().any(|item| item.as_str() == *s),
            Self::Bool(b) => {
                let needle = if *b { "true" } else { "false" };
                list.iter().any(|item| item.as_str() == needle)
            }
            Self::Null => list.iter().any(|item| item.as_str() == "null"),
            Self::Num(_) => {
                let needle = self.to_js_string();
                list.iter().any(|item| item.as_str() == needle.as_str())
            }
        }
    }
}

fn extract_field<'a>(
    subject: &'a ConditionSubject<'a>,
    zone_dwell_seconds: i64,
    after_hours: bool,
    field: RuleField,
) -> FieldValue<'a> {
    match field {
        RuleField::ObjectType => FieldValue::Str(subject.object_type),
        RuleField::Confidence => FieldValue::Num(subject.confidence),
        RuleField::FramesConfirmed => FieldValue::Num(f64::from(subject.frames_confirmed)),
        RuleField::AssociatedPerson => match subject.associated_person {
            Some(id) => FieldValue::Num(id as f64),
            None => FieldValue::Null,
        },
        RuleField::ZoneType => match subject.zone_type {
            Some(zt) => FieldValue::Str(zt.as_str()),
            None => FieldValue::Null,
        },
        RuleField::ZoneName => match subject.zone_name {
            Some(name) => FieldValue::Str(name),
            None => FieldValue::Null,
        },
        RuleField::ZoneDwellSeconds => FieldValue::Num(zone_dwell_seconds as f64),
        RuleField::AfterHours => FieldValue::Bool(after_hours),
    }
}

/// Evaluates a pre-parsed [`CompiledCondition`] without `serde_json::Value` traversal or
/// per-frame string allocations on the common string/numeric/boolean paths.
pub fn eval_compiled_condition(
    subject: &ConditionSubject<'_>,
    zone_dwell_seconds: i64,
    after_hours: bool,
    cond: &CompiledCondition,
) -> bool {
    let field_val = extract_field(subject, zone_dwell_seconds, after_hours, cond.field);

    match cond.op {
        RuleOp::Eq => field_val.strict_eq_compiled(&cond.value),
        RuleOp::Ne => !field_val.strict_eq_compiled(&cond.value),
        RuleOp::Gt => match (field_val.as_num(), &cond.value) {
            (Some(lhs), CompiledValue::Num(rhs)) => lhs > *rhs,
            _ => false,
        },
        RuleOp::Ge => match (field_val.as_num(), &cond.value) {
            (Some(lhs), CompiledValue::Num(rhs)) => lhs >= *rhs,
            _ => false,
        },
        RuleOp::Lt => match (field_val.as_num(), &cond.value) {
            (Some(lhs), CompiledValue::Num(rhs)) => lhs < *rhs,
            _ => false,
        },
        RuleOp::In => match &cond.value {
            CompiledValue::StrList(list) => field_val.in_str_list(list),
            _ => false,
        },
        RuleOp::Exists => !field_val.is_null(),
        RuleOp::Missing => field_val.is_null(),
    }
}

/// Evaluates a single [`RuleCondition`] against a track subject, dwell duration, and after-hours flag.
///
/// Mirrors `evalCondition` in `src/lib/engine.ts`.
pub fn eval_condition(
    subject: &ConditionSubject<'_>,
    zone_dwell_seconds: i64,
    after_hours: bool,
    cond: &RuleCondition,
) -> bool {
    let field_val = extract_field(subject, zone_dwell_seconds, after_hours, cond.field);

    match cond.op {
        RuleOp::Eq => field_val.strict_eq(&cond.value),
        RuleOp::Ne => !field_val.strict_eq(&cond.value),
        RuleOp::Gt => field_val
            .as_num()
            .zip(cond.value.as_f64())
            .is_some_and(|(lhs, rhs)| lhs > rhs),
        RuleOp::Ge => field_val
            .as_num()
            .zip(cond.value.as_f64())
            .is_some_and(|(lhs, rhs)| lhs >= rhs),
        RuleOp::Lt => field_val
            .as_num()
            .zip(cond.value.as_f64())
            .is_some_and(|(lhs, rhs)| lhs < rhs),
        RuleOp::In => {
            let Some(arr) = cond.value.as_array() else {
                return false;
            };
            let needle = field_val.to_js_string();
            arr.iter()
                .any(|item| item.as_str().is_some_and(|s| s == needle))
        }
        RuleOp::Exists => !field_val.is_null(),
        RuleOp::Missing => field_val.is_null(),
    }
}

/// Returns `true` when `hour` (0..=23) is outside `[from_hour, to_hour)`.
pub fn is_after_hours_hour(hour: u32, from_hour: u32, to_hour: u32) -> bool {
    hour < from_hour || hour >= to_hour
}

/// Returns `true` when the UTC timestamp falls outside business hours (`[from_hour, to_hour)`).
///
/// Default business hours are `06:00` through `22:00` UTC (`from_hour = 6, to_hour = 22`).
pub fn is_after_hours(dt: DateTime<Utc>, from_hour: u32, to_hour: u32) -> bool {
    is_after_hours_hour(dt.hour(), from_hour, to_hour)
}
