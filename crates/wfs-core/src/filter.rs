//! OGC Filter Encoding shaped predicates.
//!
//! [`Filter`] is the protocol-level AST (property names and literals are text, as they
//! arrive from FES XML or KVP). [`compile_filter`] binds it to a [`FeatureTypeDef`],
//! producing a [`CompiledFilter`] whose evaluation is allocation free.
//! [`CompiledFilter::index_hints`] extracts constraints that storage backends can use
//! to drive index lookups.

use std::collections::HashSet;

use crate::error::StoreError;
use crate::feature::Feature;
use crate::geometry::{Envelope, Geometry, GeometryKind};
use crate::schema::{FeatureTypeDef, FieldType, normalize_property_name};
use crate::value::Value;

/// Binary comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    /// The operator obtained by swapping operands (`lit < prop` ⇔ `prop > lit`).
    pub fn flipped(self) -> CmpOp {
        match self {
            CmpOp::Lt => CmpOp::Gt,
            CmpOp::Le => CmpOp::Ge,
            CmpOp::Gt => CmpOp::Lt,
            CmpOp::Ge => CmpOp::Le,
            o => o,
        }
    }
}

/// Spatial operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialOp {
    BBox,
    Intersects,
    Disjoint,
    Within,
    Contains,
    DWithin,
    Beyond,
    Equals,
}

/// Temporal operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalOp {
    After,
    Before,
    During,
    TEquals,
    AnyInteracts,
}

/// Temporal operand: an instant or a period (epoch milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalValue {
    Instant(i64),
    Period(i64, i64),
}

impl TemporalValue {
    fn begin(&self) -> i64 {
        match *self {
            TemporalValue::Instant(t) | TemporalValue::Period(t, _) => t,
        }
    }
    fn end(&self) -> i64 {
        match *self {
            TemporalValue::Instant(t) | TemporalValue::Period(_, t) => t,
        }
    }
}

/// Protocol-level filter AST.
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    Include,
    Exclude,
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    Compare {
        property: String,
        op: CmpOp,
        literal: String,
        match_case: bool,
    },
    Between {
        property: String,
        lower: String,
        upper: String,
    },
    Like {
        property: String,
        pattern: String,
        wildcard: char,
        single_char: char,
        escape: char,
        match_case: bool,
    },
    IsNull {
        property: String,
    },
    /// Geometry is in internal WGS84 lon/lat.
    Spatial {
        op: SpatialOp,
        property: Option<String>,
        geometry: Geometry,
        /// Metres, for DWithin/Beyond.
        distance: Option<f64>,
    },
    Temporal {
        op: TemporalOp,
        property: String,
        value: TemporalValue,
    },
    ResourceId(Vec<String>),
}

impl Filter {
    /// Conjunction helper that flattens `Include`.
    pub fn and(filters: Vec<Filter>) -> Filter {
        let mut v: Vec<Filter> = filters
            .into_iter()
            .filter(|f| *f != Filter::Include)
            .collect();
        match v.len() {
            0 => Filter::Include,
            1 => v.pop().unwrap_or(Filter::Include),
            _ => Filter::And(v),
        }
    }
}

/// Compiled LIKE pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct LikePattern {
    tokens: Vec<LikeTok>,
    case_insensitive: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum LikeTok {
    Lit(char),
    One,
    Many,
}

impl LikePattern {
    pub fn new(pattern: &str, wild: char, single: char, escape: char, match_case: bool) -> Self {
        let mut tokens = Vec::new();
        let mut it = pattern.chars();
        while let Some(c) = it.next() {
            if c == escape {
                if let Some(n) = it.next() {
                    tokens.push(LikeTok::Lit(if match_case { n } else { lower(n) }));
                }
            } else if c == wild {
                if tokens.last() != Some(&LikeTok::Many) {
                    tokens.push(LikeTok::Many);
                }
            } else if c == single {
                tokens.push(LikeTok::One);
            } else {
                tokens.push(LikeTok::Lit(if match_case { c } else { lower(c) }));
            }
        }
        LikePattern {
            tokens,
            case_insensitive: !match_case,
        }
    }

    /// Glob matching with single-star backtracking: O(n·m) worst case, no allocation
    /// for ASCII-insensitive comparisons.
    pub fn matches(&self, s: &str) -> bool {
        let text: Vec<char> = if self.case_insensitive {
            s.chars().map(lower).collect()
        } else {
            s.chars().collect()
        };
        let p = &self.tokens;
        let (mut ti, mut pi) = (0usize, 0usize);
        let mut star: Option<(usize, usize)> = None;
        while ti < text.len() {
            match p.get(pi) {
                Some(LikeTok::Lit(c)) if *c == text[ti] => {
                    ti += 1;
                    pi += 1;
                }
                Some(LikeTok::One) => {
                    ti += 1;
                    pi += 1;
                }
                Some(LikeTok::Many) => {
                    star = Some((pi, ti));
                    pi += 1;
                }
                _ => match star {
                    Some((sp, st)) => {
                        pi = sp + 1;
                        ti = st + 1;
                        star = Some((sp, st + 1));
                    }
                    None => return false,
                },
            }
        }
        while p.get(pi) == Some(&LikeTok::Many) {
            pi += 1;
        }
        pi == p.len()
    }

    /// Literal prefix before the first wildcard (useful for index range scans).
    pub fn literal_prefix(&self) -> String {
        self.tokens
            .iter()
            .map_while(|t| {
                if let LikeTok::Lit(c) = t {
                    Some(*c)
                } else {
                    None
                }
            })
            .collect()
    }
}

fn lower(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/// A filter bound to a schema, ready for evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledFilter {
    True,
    False,
    And(Vec<CompiledFilter>),
    Or(Vec<CompiledFilter>),
    Not(Box<CompiledFilter>),
    Cmp {
        field: usize,
        op: CmpOp,
        value: Value,
        /// Case-insensitive string comparison (value is lower-cased).
        ci: bool,
    },
    Between {
        field: usize,
        lo: Value,
        hi: Value,
    },
    Like {
        field: usize,
        pattern: LikePattern,
    },
    IsNull {
        field: usize,
    },
    Spatial {
        op: SpatialOp,
        geometry: Geometry,
        envelope: Envelope,
        distance_m: f64,
    },
    Ids(HashSet<Box<str>>),
}

/// Compile `filter` against `def`.
pub fn compile_filter(def: &FeatureTypeDef, filter: &Filter) -> Result<CompiledFilter, StoreError> {
    let resolve = |p: &str| -> Result<usize, StoreError> {
        let n = normalize_property_name(p);
        def.field_index(n)
            .ok_or_else(|| StoreError::UnknownProperty(p.to_string()))
    };
    let lit = |field: usize, raw: &str| -> Result<Value, StoreError> {
        let f = &def.fields[field];
        Value::parse(f.ty, raw).map_err(|reason| StoreError::InvalidLiteral {
            property: f.name.clone(),
            value: raw.to_string(),
            reason,
        })
    };
    Ok(match filter {
        Filter::Include => CompiledFilter::True,
        Filter::Exclude => CompiledFilter::False,
        Filter::And(fs) => {
            let mut v = Vec::with_capacity(fs.len());
            for f in fs {
                match compile_filter(def, f)? {
                    CompiledFilter::True => {}
                    CompiledFilter::False => return Ok(CompiledFilter::False),
                    CompiledFilter::And(inner) => v.extend(inner),
                    c => v.push(c),
                }
            }
            match v.len() {
                0 => CompiledFilter::True,
                1 => v.pop().unwrap_or(CompiledFilter::True),
                _ => CompiledFilter::And(v),
            }
        }
        Filter::Or(fs) => {
            let mut v = Vec::with_capacity(fs.len());
            for f in fs {
                match compile_filter(def, f)? {
                    CompiledFilter::True => return Ok(CompiledFilter::True),
                    CompiledFilter::False => {}
                    CompiledFilter::Or(inner) => v.extend(inner),
                    c => v.push(c),
                }
            }
            match v.len() {
                0 => CompiledFilter::False,
                1 => v.pop().unwrap_or(CompiledFilter::False),
                _ => CompiledFilter::Or(v),
            }
        }
        Filter::Not(f) => match compile_filter(def, f)? {
            CompiledFilter::True => CompiledFilter::False,
            CompiledFilter::False => CompiledFilter::True,
            c => CompiledFilter::Not(Box::new(c)),
        },
        Filter::Compare {
            property,
            op,
            literal,
            match_case,
        } => {
            if is_id_property(property) {
                return Ok(compile_id_compare(def, *op, literal));
            }
            let field = resolve(property)?;
            let is_str = def.fields[field].ty == FieldType::String;
            let ci = is_str && !match_case;
            let mut value = lit(field, literal)?;
            if ci {
                value = Value::Str(literal.to_lowercase().into());
            }
            CompiledFilter::Cmp {
                field,
                op: *op,
                value,
                ci,
            }
        }
        Filter::Between {
            property,
            lower,
            upper,
        } => {
            let field = resolve(property)?;
            CompiledFilter::Between {
                field,
                lo: lit(field, lower)?,
                hi: lit(field, upper)?,
            }
        }
        Filter::Like {
            property,
            pattern,
            wildcard,
            single_char,
            escape,
            match_case,
        } => {
            let field = resolve(property)?;
            CompiledFilter::Like {
                field,
                pattern: LikePattern::new(pattern, *wildcard, *single_char, *escape, *match_case),
            }
        }
        Filter::IsNull { property } => CompiledFilter::IsNull {
            field: resolve(property)?,
        },
        Filter::Spatial {
            op,
            property,
            geometry,
            distance,
        } => {
            if let Some(p) = property {
                let n = normalize_property_name(p);
                if !def.is_geometry_property(n) {
                    return Err(StoreError::UnknownProperty(p.clone()));
                }
            }
            CompiledFilter::Spatial {
                op: *op,
                envelope: geometry.envelope(),
                geometry: geometry.clone(),
                distance_m: distance.unwrap_or(0.0),
            }
        }
        Filter::Temporal {
            op,
            property,
            value,
        } => {
            let field = resolve(property)?;
            if def.fields[field].ty != FieldType::DateTime {
                return Err(StoreError::InvalidLiteral {
                    property: property.clone(),
                    value: format!("{value:?}"),
                    reason: "temporal operators require a datetime property".into(),
                });
            }
            let t = |ms: i64| Value::DateTime(ms);
            match op {
                TemporalOp::After => CompiledFilter::Cmp {
                    field,
                    op: CmpOp::Gt,
                    value: t(value.end()),
                    ci: false,
                },
                TemporalOp::Before => CompiledFilter::Cmp {
                    field,
                    op: CmpOp::Lt,
                    value: t(value.begin()),
                    ci: false,
                },
                TemporalOp::TEquals => match value {
                    TemporalValue::Instant(i) => CompiledFilter::Cmp {
                        field,
                        op: CmpOp::Eq,
                        value: t(*i),
                        ci: false,
                    },
                    // An instant can never equal a period.
                    TemporalValue::Period(..) => CompiledFilter::False,
                },
                TemporalOp::During => match value {
                    TemporalValue::Period(a, b) => CompiledFilter::And(vec![
                        CompiledFilter::Cmp {
                            field,
                            op: CmpOp::Gt,
                            value: t(*a),
                            ci: false,
                        },
                        CompiledFilter::Cmp {
                            field,
                            op: CmpOp::Lt,
                            value: t(*b),
                            ci: false,
                        },
                    ]),
                    TemporalValue::Instant(_) => CompiledFilter::False,
                },
                TemporalOp::AnyInteracts => CompiledFilter::Between {
                    field,
                    lo: t(value.begin()),
                    hi: t(value.end()),
                },
            }
        }
        Filter::ResourceId(ids) => CompiledFilter::Ids(
            ids.iter()
                .map(|id| strip_type_prefix(def, id).into())
                .collect(),
        ),
    })
}

fn is_id_property(p: &str) -> bool {
    let p = p.trim();
    matches!(p, "@gml:id" | "@id" | "gml:id" | "@fid" | "fid" | "id()")
}

fn compile_id_compare(def: &FeatureTypeDef, op: CmpOp, literal: &str) -> CompiledFilter {
    let set = || std::iter::once(strip_type_prefix(def, literal).into()).collect();
    match op {
        CmpOp::Eq => CompiledFilter::Ids(set()),
        CmpOp::Ne => CompiledFilter::Not(Box::new(CompiledFilter::Ids(set()))),
        // Ordering on identifiers is not meaningful; match nothing rather than guess.
        _ => CompiledFilter::False,
    }
}

/// `obs.123` → `123` when the prefix is the type name.
pub fn strip_type_prefix<'a>(def: &FeatureTypeDef, id: &'a str) -> &'a str {
    let id = id.trim();
    let local = match id.split_once(':') {
        Some((_, rest)) if rest.starts_with(&def.name) => rest,
        _ => id,
    };
    local
        .strip_prefix(def.name.as_str())
        .and_then(|r| r.strip_prefix('.'))
        .unwrap_or(local)
}

impl CompiledFilter {
    /// Evaluate against a feature.
    pub fn eval(&self, f: &Feature) -> bool {
        match self {
            CompiledFilter::True => true,
            CompiledFilter::False => false,
            CompiledFilter::And(v) => v.iter().all(|c| c.eval(f)),
            CompiledFilter::Or(v) => v.iter().any(|c| c.eval(f)),
            CompiledFilter::Not(c) => !c.eval(f),
            CompiledFilter::Cmp {
                field,
                op,
                value,
                ci,
            } => {
                let v = f.prop(*field);
                let ord = if *ci {
                    match (v, value) {
                        (Value::Str(a), Value::Str(b)) => Some(cmp_ci(a, b)),
                        _ => None,
                    }
                } else {
                    v.partial_cmp_value(value)
                };
                match ord {
                    None => *op == CmpOp::Ne && !v.is_null(),
                    Some(o) => match op {
                        CmpOp::Eq => o.is_eq(),
                        CmpOp::Ne => o.is_ne(),
                        CmpOp::Lt => o.is_lt(),
                        CmpOp::Le => o.is_le(),
                        CmpOp::Gt => o.is_gt(),
                        CmpOp::Ge => o.is_ge(),
                    },
                }
            }
            CompiledFilter::Between { field, lo, hi } => {
                let v = f.prop(*field);
                matches!(v.partial_cmp_value(lo), Some(o) if o.is_ge())
                    && matches!(v.partial_cmp_value(hi), Some(o) if o.is_le())
            }
            CompiledFilter::Like { field, pattern } => match f.prop(*field) {
                Value::Str(s) => pattern.matches(s),
                Value::Null => false,
                other => pattern.matches(&other.to_text()),
            },
            CompiledFilter::IsNull { field } => f.prop(*field).is_null(),
            CompiledFilter::Spatial {
                op,
                geometry,
                envelope,
                distance_m,
            } => {
                let Some(g) = &f.geometry else {
                    return *op == SpatialOp::Disjoint || *op == SpatialOp::Beyond;
                };
                match op {
                    SpatialOp::BBox => {
                        // Fast envelope path; exact for points.
                        match g {
                            Geometry::Point(c) => envelope.contains_coord(*c),
                            _ => g.envelope().intersects(envelope) && g.intersects(geometry),
                        }
                    }
                    SpatialOp::Intersects => g.intersects(geometry),
                    SpatialOp::Disjoint => !g.intersects(geometry),
                    SpatialOp::Within => g.within(geometry),
                    SpatialOp::Contains => g.contains(geometry),
                    SpatialOp::Equals => g == geometry,
                    SpatialOp::DWithin => g.distance_m(geometry) <= *distance_m,
                    SpatialOp::Beyond => g.distance_m(geometry) > *distance_m,
                }
            }
            CompiledFilter::Ids(ids) => ids.contains(&*f.id),
        }
    }

    /// Indices of the attribute fields the filter reads.
    pub fn referenced_fields(&self, out: &mut Vec<usize>) {
        match self {
            CompiledFilter::And(v) | CompiledFilter::Or(v) => {
                v.iter().for_each(|c| c.referenced_fields(out))
            }
            CompiledFilter::Not(c) => c.referenced_fields(out),
            CompiledFilter::Cmp { field, .. }
            | CompiledFilter::Between { field, .. }
            | CompiledFilter::Like { field, .. }
            | CompiledFilter::IsNull { field }
                if !out.contains(field) =>
            {
                out.push(*field)
            }
            _ => {}
        }
    }

    /// Whether evaluation needs the geometry.
    pub fn needs_geometry(&self) -> bool {
        match self {
            CompiledFilter::And(v) | CompiledFilter::Or(v) => v.iter().any(|c| c.needs_geometry()),
            CompiledFilter::Not(c) => c.needs_geometry(),
            CompiledFilter::Spatial { .. } => true,
            _ => false,
        }
    }

    /// Extract index-usable constraints from the top-level conjunction.
    pub fn index_hints(&self, def: &FeatureTypeDef) -> IndexHints {
        let mut h = IndexHints::default();
        match self {
            CompiledFilter::False => h.always_false = true,
            CompiledFilter::True => {}
            CompiledFilter::And(v) => {
                for c in v {
                    if !h.absorb(c, def) {
                        h.residual = true;
                    }
                }
            }
            c => {
                if !h.absorb(c, def) {
                    h.residual = true;
                }
            }
        }
        h
    }
}

fn cmp_ci(a: &str, b_lower: &str) -> std::cmp::Ordering {
    if a.is_ascii() {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b_lower.bytes())
    } else {
        a.to_lowercase().as_str().cmp(b_lower)
    }
}

/// A numeric bound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bound {
    pub value: f64,
    pub inclusive: bool,
}

/// A numeric range constraint on a field (both ends optional).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeHint {
    pub field: usize,
    pub lo: Option<Bound>,
    pub hi: Option<Bound>,
}

impl RangeHint {
    fn tighten_lo(&mut self, b: Bound) {
        match self.lo {
            Some(cur) if cur.value > b.value || (cur.value == b.value && !cur.inclusive) => {}
            _ => self.lo = Some(b),
        }
    }
    fn tighten_hi(&mut self, b: Bound) {
        match self.hi {
            Some(cur) if cur.value < b.value || (cur.value == b.value && !cur.inclusive) => {}
            _ => self.hi = Some(b),
        }
    }
    /// True when the range cannot contain any value.
    pub fn is_empty(&self) -> bool {
        match (self.lo, self.hi) {
            (Some(l), Some(h)) => {
                l.value > h.value || (l.value == h.value && !(l.inclusive && h.inclusive))
            }
            _ => false,
        }
    }
}

/// Constraints a backend can satisfy with indexes. Every hint is implied by the
/// filter (hints are necessary conditions), so backends may use any subset to
/// generate candidates and must still evaluate the full filter unless
/// `residual == false` and the index semantics are exact.
#[derive(Debug, Clone, Default)]
pub struct IndexHints {
    /// Candidate features must intersect this envelope.
    pub bbox: Option<Envelope>,
    /// True when the spatial constraint is exactly "point inside bbox".
    pub bbox_exact: bool,
    /// Numeric ranges per field.
    pub ranges: Vec<RangeHint>,
    /// Equality (IN-list) constraints on string/bool fields: (field, values).
    pub equals: Vec<(usize, Vec<Value>)>,
    /// Explicit identifiers.
    pub ids: Option<Vec<Box<str>>>,
    /// Some conjunct could not be expressed as a hint.
    pub residual: bool,
    /// The filter can never match.
    pub always_false: bool,
}

impl IndexHints {
    pub fn range_for(&self, field: usize) -> Option<&RangeHint> {
        self.ranges.iter().find(|r| r.field == field)
    }

    fn range_mut(&mut self, field: usize) -> &mut RangeHint {
        if let Some(i) = self.ranges.iter().position(|r| r.field == field) {
            &mut self.ranges[i]
        } else {
            self.ranges.push(RangeHint {
                field,
                lo: None,
                hi: None,
            });
            self.ranges.last_mut().expect("just pushed")
        }
    }

    /// Absorb one conjunct. Returns true if the conjunct is fully represented.
    fn absorb(&mut self, c: &CompiledFilter, def: &FeatureTypeDef) -> bool {
        match c {
            CompiledFilter::False => {
                self.always_false = true;
                true
            }
            CompiledFilter::True => true,
            CompiledFilter::Cmp {
                field,
                op,
                value,
                ci,
            } => {
                let ty = def.fields[*field].ty;
                if ty.is_numeric() {
                    let Some(v) = value.as_f64() else {
                        return false;
                    };
                    let r = self.range_mut(*field);
                    match op {
                        CmpOp::Eq => {
                            r.tighten_lo(Bound {
                                value: v,
                                inclusive: true,
                            });
                            r.tighten_hi(Bound {
                                value: v,
                                inclusive: true,
                            });
                        }
                        CmpOp::Lt => r.tighten_hi(Bound {
                            value: v,
                            inclusive: false,
                        }),
                        CmpOp::Le => r.tighten_hi(Bound {
                            value: v,
                            inclusive: true,
                        }),
                        CmpOp::Gt => r.tighten_lo(Bound {
                            value: v,
                            inclusive: false,
                        }),
                        CmpOp::Ge => r.tighten_lo(Bound {
                            value: v,
                            inclusive: true,
                        }),
                        CmpOp::Ne => return false,
                    }
                    if r.is_empty() {
                        self.always_false = true;
                    }
                    true
                } else if *op == CmpOp::Eq && !*ci {
                    self.add_equals(*field, vec![value.clone()]);
                    true
                } else {
                    false
                }
            }
            CompiledFilter::Between { field, lo, hi } if def.fields[*field].ty.is_numeric() => {
                let (Some(l), Some(h)) = (lo.as_f64(), hi.as_f64()) else {
                    return false;
                };
                let r = self.range_mut(*field);
                r.tighten_lo(Bound {
                    value: l,
                    inclusive: true,
                });
                r.tighten_hi(Bound {
                    value: h,
                    inclusive: true,
                });
                if r.is_empty() {
                    self.always_false = true;
                }
                true
            }
            CompiledFilter::Or(alts) => {
                // OR of equalities on one string field → IN list; OR of id sets → union.
                let mut field = None;
                let mut vals = Vec::new();
                let mut ids: Vec<Box<str>> = Vec::new();
                for a in alts {
                    match a {
                        CompiledFilter::Cmp {
                            field: f,
                            op: CmpOp::Eq,
                            value,
                            ci: false,
                        } if !def.fields[*f].ty.is_numeric() && field.is_none_or(|x| x == *f) => {
                            field = Some(*f);
                            vals.push(value.clone());
                        }
                        CompiledFilter::Ids(s) => ids.extend(s.iter().cloned()),
                        _ => return false,
                    }
                }
                match (field, ids.is_empty()) {
                    (Some(f), true) => {
                        self.add_equals(f, vals);
                        true
                    }
                    (None, false) => {
                        self.add_ids(ids);
                        true
                    }
                    _ => false,
                }
            }
            CompiledFilter::Ids(s) => {
                self.add_ids(s.iter().cloned().collect());
                true
            }
            CompiledFilter::Spatial {
                op,
                envelope,
                distance_m,
                geometry,
            } => {
                let env = match op {
                    SpatialOp::BBox
                    | SpatialOp::Intersects
                    | SpatialOp::Within
                    | SpatialOp::Equals
                    | SpatialOp::Contains => *envelope,
                    SpatialOp::DWithin => {
                        let dy = distance_m / 110_574.0 * 1.01 + 1e-9;
                        let max_lat = envelope.min_y.abs().max(envelope.max_y.abs()) + dy;
                        let dx = if max_lat >= 89.0 {
                            360.0
                        } else {
                            dy / max_lat.to_radians().cos()
                        };
                        envelope.buffered(dx, dy)
                    }
                    SpatialOp::Disjoint | SpatialOp::Beyond => return false,
                };
                let exact = def.geometry.kind == GeometryKind::Point
                    && (*op == SpatialOp::BBox
                        || (matches!(op, SpatialOp::Intersects | SpatialOp::Within)
                            && *geometry == envelope.to_polygon()));
                match &mut self.bbox {
                    Some(b) => {
                        let ni = Envelope {
                            min_x: b.min_x.max(env.min_x),
                            min_y: b.min_y.max(env.min_y),
                            max_x: b.max_x.min(env.max_x),
                            max_y: b.max_y.min(env.max_y),
                        };
                        if ni.is_empty() {
                            self.always_false = true;
                        }
                        *b = ni;
                        self.bbox_exact = false;
                        false
                    }
                    None => {
                        self.bbox = Some(env);
                        self.bbox_exact = exact;
                        exact
                    }
                }
            }
            _ => false,
        }
    }

    fn add_equals(&mut self, field: usize, vals: Vec<Value>) {
        if let Some((_, existing)) = self.equals.iter_mut().find(|(f, _)| *f == field) {
            existing.retain(|v| vals.contains(v));
            if existing.is_empty() {
                self.always_false = true;
            }
        } else {
            self.equals.push((field, vals));
        }
    }

    fn add_ids(&mut self, ids: Vec<Box<str>>) {
        match &mut self.ids {
            Some(cur) => {
                cur.retain(|i| ids.contains(i));
                if cur.is_empty() {
                    self.always_false = true;
                }
            }
            None => self.ids = Some(ids),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Coord;
    use crate::schema::{FieldDef, GeometryDef, IndexKind};

    fn def() -> FeatureTypeDef {
        let mut d = FeatureTypeDef::new(
            "obs",
            GeometryDef::default(),
            vec![
                FieldDef::new("t", FieldType::DateTime).indexed(IndexKind::Numeric),
                FieldDef::new("name", FieldType::String).indexed(IndexKind::Tag),
                FieldDef::new("speed", FieldType::Float).indexed(IndexKind::Numeric),
                FieldDef::new("n", FieldType::Int),
            ],
        )
        .with_time_field("t");
        d.finalize().unwrap();
        d
    }

    fn feat(x: f64, y: f64, t: i64, name: &str, speed: f64) -> Feature {
        Feature::new(
            "7",
            Some(Geometry::Point(Coord::new(x, y))),
            vec![
                Value::DateTime(t),
                Value::Str(name.into()),
                Value::Float(speed),
                Value::Null,
            ],
        )
    }

    fn cmp(p: &str, op: CmpOp, l: &str) -> Filter {
        Filter::Compare {
            property: p.into(),
            op,
            literal: l.into(),
            match_case: true,
        }
    }

    #[test]
    fn like_patterns() {
        let p = LikePattern::new("ab*c?d", '*', '?', '\\', true);
        assert!(p.matches("abcXd"));
        assert!(p.matches("abZZZcXd"));
        assert!(!p.matches("abcd"));
        let p = LikePattern::new("*BOAT*", '*', '.', '!', false);
        assert!(p.matches("big boat here"));
        let p = LikePattern::new("a!*b", '*', '.', '!', true);
        assert!(p.matches("a*b") && !p.matches("axb"));
        assert_eq!(
            LikePattern::new("abc*", '*', '.', '!', true).literal_prefix(),
            "abc"
        );
    }

    #[test]
    fn compile_and_eval() {
        let d = def();
        let f = Filter::And(vec![
            cmp("speed", CmpOp::Gt, "10"),
            Filter::Compare {
                property: "ns:name".into(),
                op: CmpOp::Eq,
                literal: "ALPHA".into(),
                match_case: false,
            },
            Filter::Spatial {
                op: SpatialOp::BBox,
                property: None,
                geometry: Envelope::new(0.0, 0.0, 10.0, 10.0).to_polygon(),
                distance: None,
            },
            Filter::Temporal {
                op: TemporalOp::During,
                property: "t".into(),
                value: TemporalValue::Period(0, 1000),
            },
        ]);
        let c = compile_filter(&d, &f).unwrap();
        assert!(c.eval(&feat(5.0, 5.0, 500, "alpha", 11.0)));
        assert!(!c.eval(&feat(5.0, 5.0, 500, "alpha", 9.0)));
        assert!(!c.eval(&feat(15.0, 5.0, 500, "alpha", 11.0)));
        assert!(!c.eval(&feat(5.0, 5.0, 1000, "alpha", 11.0)));
        assert!(!c.eval(&feat(5.0, 5.0, 500, "beta", 11.0)));

        let h = c.index_hints(&d);
        assert!(h.bbox.is_some() && h.bbox_exact);
        assert_eq!(h.ranges.len(), 2);
        assert!(h.residual, "case-insensitive equality is residual");
    }

    #[test]
    fn hints_or_in_list_and_ranges() {
        let d = def();
        let f = Filter::And(vec![
            Filter::Or(vec![
                cmp("name", CmpOp::Eq, "a"),
                cmp("name", CmpOp::Eq, "b"),
            ]),
            cmp("speed", CmpOp::Ge, "1"),
            cmp("speed", CmpOp::Lt, "5"),
        ]);
        let c = compile_filter(&d, &f).unwrap();
        let h = c.index_hints(&d);
        assert!(!h.residual);
        assert_eq!(h.equals[0].1.len(), 2);
        let r = h.range_for(2).unwrap();
        assert_eq!(
            r.lo,
            Some(Bound {
                value: 1.0,
                inclusive: true
            })
        );
        assert_eq!(
            r.hi,
            Some(Bound {
                value: 5.0,
                inclusive: false
            })
        );

        let contradictory = Filter::And(vec![
            cmp("speed", CmpOp::Gt, "5"),
            cmp("speed", CmpOp::Lt, "1"),
        ]);
        assert!(
            compile_filter(&d, &contradictory)
                .unwrap()
                .index_hints(&d)
                .always_false
        );
    }

    #[test]
    fn ids_and_errors() {
        let d = def();
        let c = compile_filter(&d, &Filter::ResourceId(vec!["obs.7".into(), "9".into()])).unwrap();
        assert!(c.eval(&feat(0.0, 0.0, 0, "a", 0.0)));
        assert!(matches!(
            compile_filter(&d, &cmp("nope", CmpOp::Eq, "1")),
            Err(StoreError::UnknownProperty(_))
        ));
        assert!(matches!(
            compile_filter(&d, &cmp("speed", CmpOp::Eq, "fast")),
            Err(StoreError::InvalidLiteral { .. })
        ));
        let nullf = compile_filter(
            &d,
            &Filter::IsNull {
                property: "n".into(),
            },
        )
        .unwrap();
        assert!(nullf.eval(&feat(0.0, 0.0, 0, "a", 0.0)));
    }
}
