use std::collections::HashMap;

use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::parts::IsoPart;

#[derive(Debug, Error)]
pub enum IsoError {
    #[error("failed to parse Excalidraw JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing library part: {0}")]
    MissingPart(String),
}

pub type Result<T> = std::result::Result<T, IsoError>;

/// Pre-parsed bounding box and raw Excalidraw v2 elements of one item from `.excalidrawlib`.
#[derive(Debug, Clone)]
pub struct LibraryPartTemplate {
    pub id: String,
    pub name: String,
    pub width: f64,
    pub height: f64,
    pub elements: Vec<Value>,
}

/// Runtime loader and cloner for `anvil-agents-parts.excalidrawlib`.
#[derive(Debug, Clone)]
pub struct IsoLibrary {
    raw_json: String,
    parts: HashMap<String, LibraryPartTemplate>,
}

impl IsoLibrary {
    /// Parse an Excalidraw v2 `.excalidrawlib` JSON document.
    pub fn from_json(raw_json: &str) -> Result<Self> {
        let root: Value = serde_json::from_str(raw_json)?;
        let mut parts = HashMap::new();

        if let Some(items) = root.get("libraryItems").and_then(Value::as_array) {
            for (idx, item) in items.iter().enumerate() {
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("anvil-part-{idx:02}"));
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_string();
                let elems = item
                    .get("elements")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let (min_x, min_y, max_x, max_y) = compute_bounds(&elems);
                // Normalize every template to (0, 0) origin so placement is always predictable.
                let normalized: Vec<Value> = elems
                    .into_iter()
                    .map(|mut el| {
                        if let Some(obj) = el.as_object_mut() {
                            if let Some(x) = obj.get("x").and_then(Value::as_f64) {
                                obj.insert("x".into(), json!(x - min_x));
                            }
                            if let Some(y) = obj.get("y").and_then(Value::as_f64) {
                                obj.insert("y".into(), json!(y - min_y));
                            }
                        }
                        el
                    })
                    .collect();

                parts.insert(
                    id.clone(),
                    LibraryPartTemplate {
                        id,
                        name,
                        width: (max_x - min_x).max(1.0),
                        height: (max_y - min_y).max(1.0),
                        elements: normalized,
                    },
                );
            }
        }

        Ok(Self {
            raw_json: raw_json.to_string(),
            parts,
        })
    }

    pub fn raw_json(&self) -> &str {
        &self.raw_json
    }

    pub fn part_count(&self) -> usize {
        self.parts.len()
    }

    pub fn get(&self, part: IsoPart) -> Option<&LibraryPartTemplate> {
        self.parts.get(part.id())
    }

    /// Deep-clone a library part's Excalidraw v2 elements positioned at `(x, y)` with
    /// uniform `scale`, optional `opacity` (0..=100), optional embedded text replacement,
    /// and deterministic unique IDs + `groupIds` tagged with `customData.anvilViz = true`.
    #[allow(clippy::too_many_arguments)]
    pub fn instantiate(
        &self,
        part: IsoPart,
        instance_key: &str,
        x: f64,
        y: f64,
        scale: f64,
        opacity: Option<u8>,
        label_override: Option<&str>,
        zone_tag: &str,
    ) -> Vec<Value> {
        let Some(template) = self.get(part) else {
            return Vec::new();
        };

        let mut group_map: HashMap<String, String> = HashMap::new();
        let mut text_replaced = false;
        let mut out = Vec::with_capacity(template.elements.len());

        for (idx, raw) in template.elements.iter().enumerate() {
            let mut el = raw.clone();
            let Some(obj) = el.as_object_mut() else {
                continue;
            };

            let new_id = format!("av_{instance_key}_{idx}");
            let seed = stable_hash(&new_id) as u32;
            obj.insert("id".into(), json!(new_id));
            obj.insert("seed".into(), json!(seed.max(1)));
            obj.insert("version".into(), json!(2));
            obj.insert("versionNonce".into(), json!(seed.wrapping_mul(31).max(1)));
            obj.insert("isDeleted".into(), json!(false));
            obj.insert("locked".into(), json!(false));

            // Remap groupIds so cloned parts remain grouped independently from each other.
            let new_groups: Vec<Value> = obj
                .get("groupIds")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|gid| {
                            let mapped = group_map
                                .entry(gid.to_string())
                                .or_insert_with(|| format!("grp_{instance_key}_{}", gid));
                            json!(mapped)
                        })
                        .collect()
                })
                .unwrap_or_default();
            obj.insert("groupIds".into(), Value::Array(new_groups));

            // Scale + translate coordinates & geometry cleanly.
            let ex = obj.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let ey = obj.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let ew = obj.get("width").and_then(Value::as_f64).unwrap_or(0.0);
            let eh = obj.get("height").and_then(Value::as_f64).unwrap_or(0.0);
            obj.insert("x".into(), json!(x + ex * scale));
            obj.insert("y".into(), json!(y + ey * scale));
            obj.insert("width".into(), json!(ew * scale));
            obj.insert("height".into(), json!(eh * scale));

            if let Some(points) = obj.get("points").and_then(Value::as_array).cloned() {
                let scaled_pts: Vec<Value> = points
                    .into_iter()
                    .map(|pt| {
                        if let Some(pair) = pt.as_array()
                            && pair.len() >= 2
                        {
                            let px = pair[0].as_f64().unwrap_or(0.0) * scale;
                            let py = pair[1].as_f64().unwrap_or(0.0) * scale;
                            json!([px, py])
                        } else {
                            pt
                        }
                    })
                    .collect();
                obj.insert("points".into(), Value::Array(scaled_pts));
            }

            if let Some(op) = opacity {
                obj.insert("opacity".into(), json!(op.min(100)));
            }

            let is_text = obj.get("type").and_then(Value::as_str) == Some("text");
            if is_text {
                let fs = obj.get("fontSize").and_then(Value::as_f64).unwrap_or(14.0);
                let scaled_fs = (fs * scale).clamp(9.0, 28.0);
                obj.insert("fontSize".into(), json!(scaled_fs));
                if let Some(label) = label_override
                    && !text_replaced
                {
                    text_replaced = true;
                    obj.insert("text".into(), json!(label));
                    obj.insert("originalText".into(), json!(label));
                    let est_w = (label.chars().count() as f64) * scaled_fs * 0.62;
                    obj.insert("width".into(), json!(est_w.max(16.0)));
                }
            }

            // Clear boundElements / containerId to avoid stale cross-ID references.
            obj.insert("boundElements".into(), json!([]));
            if is_text {
                obj.insert("containerId".into(), Value::Null);
            }

            obj.insert(
                "customData".into(),
                json!({
                    "anvilViz": true,
                    "partId": part.id(),
                    "zone": zone_tag,
                    "instanceKey": instance_key,
                }),
            );

            out.push(el);
        }

        out
    }
}

/// Build a valid Excalidraw v2 standalone text callout element tagged as managed by `anvil-iso`.
#[allow(clippy::too_many_arguments)]
pub fn make_text_element(
    id: &str,
    x: f64,
    y: f64,
    text: &str,
    font_size: f64,
    color: &str,
    zone_tag: &str,
    opacity: u8,
) -> Value {
    let lines: Vec<&str> = text.lines().collect();
    let max_chars = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1);
    let line_count = lines.len().max(1);
    let width = (max_chars as f64) * font_size * 0.62 + 8.0;
    let height = (line_count as f64) * font_size * 1.25;
    let seed = stable_hash(id) as u32;

    let mut obj = Map::new();
    obj.insert("id".into(), json!(id));
    obj.insert("type".into(), json!("text"));
    obj.insert("x".into(), json!(x));
    obj.insert("y".into(), json!(y));
    obj.insert("width".into(), json!(width));
    obj.insert("height".into(), json!(height));
    obj.insert("angle".into(), json!(0));
    obj.insert("strokeColor".into(), json!(color));
    obj.insert("backgroundColor".into(), json!("transparent"));
    obj.insert("fillStyle".into(), json!("solid"));
    obj.insert("strokeWidth".into(), json!(2));
    obj.insert("strokeStyle".into(), json!("solid"));
    obj.insert("roughness".into(), json!(0));
    obj.insert("opacity".into(), json!(opacity.min(100)));
    obj.insert("groupIds".into(), json!([]));
    obj.insert("frameId".into(), Value::Null);
    obj.insert("roundness".into(), Value::Null);
    obj.insert("seed".into(), json!(seed.max(1)));
    obj.insert("version".into(), json!(2));
    obj.insert("versionNonce".into(), json!(seed.wrapping_mul(17).max(1)));
    obj.insert("isDeleted".into(), json!(false));
    obj.insert("boundElements".into(), json!([]));
    obj.insert("updated".into(), json!(1700000000000_i64));
    obj.insert("link".into(), Value::Null);
    obj.insert("locked".into(), json!(false));
    obj.insert("text".into(), json!(text));
    obj.insert("originalText".into(), json!(text));
    obj.insert("fontSize".into(), json!(font_size));
    obj.insert("fontFamily".into(), json!(3)); // monospace matching diagram annotations
    obj.insert("textAlign".into(), json!("left"));
    obj.insert("verticalAlign".into(), json!("top"));
    obj.insert("containerId".into(), Value::Null);
    obj.insert("autoResize".into(), json!(true));
    obj.insert("lineHeight".into(), json!(1.25));
    obj.insert(
        "customData".into(),
        json!({ "anvilViz": true, "zone": zone_tag }),
    );
    Value::Object(obj)
}

/// Build a valid Excalidraw v2 rounded pill/card rectangle element (e.g. cutoff banner or status pill).
#[allow(clippy::too_many_arguments)]
pub fn make_card_element(
    id: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    stroke: &str,
    background: &str,
    stroke_style: &str,
    zone_tag: &str,
) -> Value {
    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "rectangle",
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "angle": 0,
        "strokeColor": stroke,
        "backgroundColor": background,
        "fillStyle": "solid",
        "strokeWidth": 2,
        "strokeStyle": stroke_style,
        "roughness": 1,
        "opacity": 95,
        "groupIds": [],
        "frameId": null,
        "roundness": { "type": 3 },
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(19).max(1),
        "isDeleted": false,
        "boundElements": [],
        "updated": 1700000000000_i64,
        "link": null,
        "locked": false,
        "customData": { "anvilViz": true, "zone": zone_tag }
    })
}

/// Build a valid Excalidraw v2 dashed or solid connector/cutoff line between two points.
#[allow(clippy::too_many_arguments)]
pub fn make_line_element(
    id: &str,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    color: &str,
    stroke_style: &str,
    zone_tag: &str,
) -> Value {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "line",
        "x": x1,
        "y": y1,
        "width": dx.abs(),
        "height": dy.abs(),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 2,
        "strokeStyle": stroke_style,
        "roughness": 1,
        "opacity": 95,
        "groupIds": [],
        "frameId": null,
        "roundness": null,
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(23).max(1),
        "isDeleted": false,
        "boundElements": [],
        "updated": 1700000000000_i64,
        "link": null,
        "locked": false,
        "points": [[0.0, 0.0], [dx, dy]],
        "lastCommittedPoint": null,
        "startBinding": null,
        "endBinding": null,
        "startArrowhead": null,
        "endArrowhead": null,
        "customData": { "anvilViz": true, "zone": zone_tag }
    })
}

fn compute_bounds(elements: &[Value]) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for el in elements {
        let x = el.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = el.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        let w = el.get("width").and_then(Value::as_f64).unwrap_or(0.0);
        let h = el.get("height").and_then(Value::as_f64).unwrap_or(0.0);
        min_x = min_x.min(x).min(x + w);
        min_y = min_y.min(y).min(y + h);
        max_x = max_x.max(x).max(x + w);
        max_y = max_y.max(y).max(y + h);
    }

    if !min_x.is_finite() {
        (0.0, 0.0, 1.0, 1.0)
    } else {
        (min_x, min_y, max_x, max_y)
    }
}

fn stable_hash(input: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
