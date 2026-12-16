//! Clean, zero-embed `.excalidraw` v2 JSON exporter driven directly by the modern
//! Houdini Canvas2D [`RenderScene`] IR.
//!
//! Exports the REAL live factory (Agent Hall, Composable Contexts Hub, Cluster Mesh,
//! Splitter Hub, Belt Runs, Project Floors, Worktree Boards, FS Islands, Connectors,
//! Context Wires, and Labels) without embedding any static `.excalidraw`/`.excalidrawlib` blobs.

use serde_json::{Value, json};

use crate::grid::{IsoCoord, ScreenPoint};
use crate::render_ir::{RenderPrimitive, RenderScene};
use crate::scene::WORLD_ORIGIN;
use crate::sop::IsoPalette;

/// Export a standalone `.excalidraw` v2 JSON document from the live [`RenderScene`].
pub fn render_scene_to_excalidraw(scene: &RenderScene) -> Value {
    let mut elements: Vec<Value> = Vec::with_capacity(scene.primitives.len() * 3);
    let mut seq: u64 = 1;

    for prim in &scene.primitives {
        match prim {
            RenderPrimitive::Box {
                id,
                x,
                y,
                z,
                w,
                d,
                h,
                palette,
                opacity,
                dashed,
                face_label,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *w,
                    *d,
                    *h,
                    *palette,
                    *opacity,
                    *dashed,
                    face_label.as_deref(),
                );
            }
            RenderPrimitive::FsNode {
                id,
                name,
                x,
                y,
                z,
                w,
                d,
                h,
                palette,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *w,
                    *d,
                    *h,
                    *palette,
                    1.0,
                    false,
                    Some(name.as_str()),
                );
            }
            RenderPrimitive::WorktreeNode {
                id,
                label,
                x,
                y,
                z,
                w,
                d,
                h,
                palette,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *w,
                    *d,
                    *h,
                    *palette,
                    1.0,
                    false,
                    Some(label.as_str()),
                );
            }
            RenderPrimitive::PortDock {
                id,
                x,
                y,
                z,
                w,
                d,
                stencil,
                palette,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *w,
                    *d,
                    0.45,
                    *palette,
                    1.0,
                    false,
                    Some(stencil.as_str()),
                );
            }
            RenderPrimitive::SplitterHub {
                id,
                x,
                y,
                z,
                w,
                d,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *w,
                    *d,
                    0.85,
                    IsoPalette::Dark,
                    1.0,
                    false,
                    Some("ROUTER"),
                );
            }
            RenderPrimitive::RoadsideBanner {
                id,
                x,
                y,
                z,
                w,
                d,
                h,
                post_h,
                headline,
                palette,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    z + post_h,
                    *w,
                    *d,
                    *h,
                    *palette,
                    1.0,
                    false,
                    Some(headline.as_str()),
                );
            }
            RenderPrimitive::Belt {
                id,
                x,
                y,
                z,
                length,
                width,
                palette,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *length,
                    *width,
                    0.22,
                    *palette,
                    1.0,
                    false,
                    None,
                );
            }
            RenderPrimitive::BeltRun {
                id,
                waypoints,
                palette,
                ..
            } => {
                if waypoints.len() >= 2 {
                    let pts: Vec<ScreenPoint> = waypoints
                        .iter()
                        .map(|c| c.project_from(WORLD_ORIGIN))
                        .collect();
                    let colors = palette.colors();
                    elements.push(make_polyline_element(
                        &format!("ex_{seq}_{id}"),
                        &pts,
                        colors.stroke,
                        "transparent",
                        3.0,
                        false,
                        false,
                        95,
                    ));
                    seq += 1;
                }
            }
            RenderPrimitive::CutoffPlane {
                id,
                x,
                y,
                z,
                w,
                d,
                badge,
                ..
            } => {
                push_iso_prism(
                    &mut elements,
                    &mut seq,
                    id,
                    *x,
                    *y,
                    *z,
                    *w,
                    *d,
                    0.12,
                    IsoPalette::Red,
                    0.45,
                    true,
                    Some(badge.as_str()),
                );
            }
            RenderPrimitive::Connector {
                id,
                from,
                to,
                color,
                dashed,
                ..
            } => {
                elements.push(make_arrow_element(
                    &format!("ex_{seq}_{id}"),
                    from.project_from(WORLD_ORIGIN),
                    to.project_from(WORLD_ORIGIN),
                    color,
                    *dashed,
                ));
                seq += 1;
            }
            RenderPrimitive::ContextWire {
                id,
                from,
                to,
                color,
                dashed,
                ..
            } => {
                elements.push(make_arrow_element(
                    &format!("ex_{seq}_{id}"),
                    from.project_from(WORLD_ORIGIN),
                    to.project_from(WORLD_ORIGIN),
                    color,
                    *dashed,
                ));
                seq += 1;
            }
            RenderPrimitive::ExternalCable {
                id,
                from,
                elbow_outer,
                elbow_inner,
                to,
                color,
                label,
                ..
            } => {
                let pts = [
                    from.project_from(WORLD_ORIGIN),
                    elbow_outer.project_from(WORLD_ORIGIN),
                    elbow_inner.project_from(WORLD_ORIGIN),
                    to.project_from(WORLD_ORIGIN),
                ];
                elements.push(make_polyline_element(
                    &format!("ex_{seq}_{id}"),
                    &pts,
                    color,
                    "transparent",
                    2.0,
                    false,
                    false,
                    90,
                ));
                seq += 1;
                elements.push(make_text_element(
                    &format!("ex_{seq}_{id}_lbl"),
                    pts[1].x,
                    pts[1].y - 12.0,
                    label,
                    10.0,
                    color,
                ));
                seq += 1;
            }
            RenderPrimitive::FloorCaption {
                id,
                at,
                title,
                metric,
                color,
                ..
            } => {
                let pt = at.project_from(WORLD_ORIGIN);
                let text = match metric {
                    Some(m) if !m.trim().is_empty() => format!("{title} · {m}"),
                    _ => title.clone(),
                };
                elements.push(make_text_element(
                    &format!("ex_{seq}_{id}"),
                    pt.x,
                    pt.y,
                    &text,
                    11.0,
                    color,
                ));
                seq += 1;
            }
            RenderPrimitive::ModelTag {
                id,
                at,
                model_label,
                detail,
                ..
            } => {
                let pt = at.project_from(WORLD_ORIGIN);
                let text = match detail {
                    Some(d) if !d.trim().is_empty() => format!("{model_label} ({d})"),
                    _ => model_label.clone(),
                };
                elements.push(make_text_element(
                    &format!("ex_{seq}_{id}"),
                    pt.x,
                    pt.y,
                    &text,
                    10.0,
                    "#2b8a3e",
                ));
                seq += 1;
            }
            RenderPrimitive::IsoBadge {
                id,
                at,
                text,
                fg,
                ..
            } => {
                let pt = at.project_from(WORLD_ORIGIN);
                elements.push(make_text_element(
                    &format!("ex_{seq}_{id}"),
                    pt.x,
                    pt.y,
                    text,
                    10.0,
                    fg,
                ));
                seq += 1;
            }
            RenderPrimitive::FileEditBeam {
                id,
                from,
                to,
                color,
                ..
            } => {
                elements.push(make_arrow_element(
                    &format!("ex_{seq}_{id}"),
                    from.project_from(WORLD_ORIGIN),
                    to.project_from(WORLD_ORIGIN),
                    color,
                    true,
                ));
                seq += 1;
            }
            RenderPrimitive::TimerDial { .. }
            | RenderPrimitive::IsoActionChip { .. }
            | RenderPrimitive::ConveyorParcel { .. } => {}
        }
    }

    json!({
        "type": "excalidraw",
        "version": 2,
        "source": "https://github.com/hazyforge/anvil-agents",
        "elements": elements,
        "appState": {
            "gridSize": null,
            "viewBackgroundColor": "#ffffff"
        },
        "files": {}
    })
}

#[allow(clippy::too_many_arguments)]
fn push_iso_prism(
    out: &mut Vec<Value>,
    seq: &mut u64,
    id: &str,
    x: f64,
    y: f64,
    z: f64,
    w: f64,
    d: f64,
    h: f64,
    palette: IsoPalette,
    opacity: f64,
    dashed: bool,
    label: Option<&str>,
) {
    let colors = palette.colors();
    let op = (opacity.clamp(0.1, 1.0) * 100.0).round() as u32;
    let proj = |ix: f64, iy: f64, iz: f64| IsoCoord::new(ix, iy, iz).project_from(WORLD_ORIGIN);

    let t0 = proj(x, y, z + h);
    let t1 = proj(x + w, y, z + h);
    let t2 = proj(x + w, y + d, z + h);
    let t3 = proj(x, y + d, z + h);

    if h > 0.01 {
        let b1 = proj(x + w, y, z);
        let b2 = proj(x + w, y + d, z);
        let b3 = proj(x, y + d, z);
        // Left front face (y + d)
        out.push(make_polyline_element(
            &format!("ex_{}_{id}_l", *seq),
            &[t3, t2, b2, b3, t3],
            colors.stroke,
            colors.left,
            1.2,
            dashed,
            true,
            op,
        ));
        *seq += 1;
        // Right front face (x + w)
        out.push(make_polyline_element(
            &format!("ex_{}_{id}_r", *seq),
            &[t1, t2, b2, b1, t1],
            colors.stroke,
            colors.right,
            1.2,
            dashed,
            true,
            op,
        ));
        *seq += 1;
    }

    // Top face
    out.push(make_polyline_element(
        &format!("ex_{}_{id}_t", *seq),
        &[t0, t1, t2, t3, t0],
        colors.stroke,
        colors.top,
        1.4,
        dashed,
        true,
        op,
    ));
    *seq += 1;

    if let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) {
        let center = proj(x + w * 0.5, y + d * 0.5, z + h);
        out.push(make_text_element(
            &format!("ex_{}_{id}_txt", *seq),
            center.x - (lbl.len().min(20) as f64 * 3.0),
            center.y - 6.0,
            lbl,
            10.0,
            colors.text,
        ));
        *seq += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn make_polyline_element(
    id: &str,
    pts: &[ScreenPoint],
    stroke: &str,
    bg: &str,
    stroke_width: f64,
    dashed: bool,
    closed: bool,
    opacity: u32,
) -> Value {
    let origin = pts.first().copied().unwrap_or_default();
    let rel: Vec<Value> = pts
        .iter()
        .map(|p| json!([p.x - origin.x, p.y - origin.y]))
        .collect();
    let (min_x, max_x, min_y, max_y) = pts.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY),
        |(min_x, max_x, min_y, max_y), p| {
            (
                min_x.min(p.x - origin.x),
                max_x.max(p.x - origin.x),
                min_y.min(p.y - origin.y),
                max_y.max(p.y - origin.y),
            )
        },
    );
    json!({
        "id": id,
        "type": "line",
        "x": origin.x,
        "y": origin.y,
        "width": (max_x - min_x).abs().max(1.0),
        "height": (max_y - min_y).abs().max(1.0),
        "angle": 0,
        "strokeColor": stroke,
        "backgroundColor": bg,
        "fillStyle": "solid",
        "strokeWidth": stroke_width,
        "strokeStyle": if dashed { "dashed" } else { "solid" },
        "roughness": 0,
        "opacity": opacity,
        "groupIds": [],
        "frameId": null,
        "roundness": null,
        "seed": 1,
        "version": 1,
        "versionNonce": 1,
        "isDeleted": false,
        "boundElements": null,
        "updated": 1,
        "link": null,
        "locked": false,
        "points": rel,
        "lastCommittedPoint": null,
        "startBinding": null,
        "endBinding": null,
        "startArrowhead": null,
        "endArrowhead": null,
        "polygon": closed
    })
}

fn make_arrow_element(
    id: &str,
    from: ScreenPoint,
    to: ScreenPoint,
    color: &str,
    dashed: bool,
) -> Value {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    json!({
        "id": id,
        "type": "arrow",
        "x": from.x,
        "y": from.y,
        "width": dx.abs().max(1.0),
        "height": dy.abs().max(1.0),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 1.6,
        "strokeStyle": if dashed { "dashed" } else { "solid" },
        "roughness": 0,
        "opacity": 90,
        "groupIds": [],
        "frameId": null,
        "roundness": null,
        "seed": 1,
        "version": 1,
        "versionNonce": 1,
        "isDeleted": false,
        "boundElements": null,
        "updated": 1,
        "link": null,
        "locked": false,
        "points": [[0.0, 0.0], [dx, dy]],
        "lastCommittedPoint": null,
        "startBinding": null,
        "endBinding": null,
        "startArrowhead": null,
        "endArrowhead": "arrow"
    })
}

fn make_text_element(
    id: &str,
    x: f64,
    y: f64,
    text: &str,
    font_size: f64,
    color: &str,
) -> Value {
    let lines = text.lines().count().max(1) as f64;
    let max_cols = text.lines().map(|l| l.chars().count()).max().unwrap_or(1) as f64;
    json!({
        "id": id,
        "type": "text",
        "x": x,
        "y": y,
        "width": (max_cols * font_size * 0.62).max(16.0),
        "height": (lines * font_size * 1.25).max(14.0),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 1,
        "strokeStyle": "solid",
        "roughness": 0,
        "opacity": 100,
        "groupIds": [],
        "frameId": null,
        "roundness": null,
        "seed": 1,
        "version": 1,
        "versionNonce": 1,
        "isDeleted": false,
        "boundElements": null,
        "updated": 1,
        "link": null,
        "locked": false,
        "text": text,
        "fontSize": font_size,
        "fontFamily": 3,
        "textAlign": "left",
        "verticalAlign": "top",
        "containerId": null,
        "originalText": text,
        "autoResize": true,
        "lineHeight": 1.25
    })
}
