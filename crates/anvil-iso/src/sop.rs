use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::grid::{IsoCoord, ScreenPoint};

/// 3-face isometric shading palette matching `anvil-agents-parts.excalidrawlib`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsoPalette {
    Grey,
    Dark,
    Orange,
    Blue,
    Purple,
    Green,
    Red,
    Yellow,
    Cyan,
    Pink,
}

#[derive(Debug, Clone, Copy)]
pub struct PaletteColors {
    pub stroke: &'static str,
    pub top: &'static str,
    pub left: &'static str,
    pub right: &'static str,
    pub text: &'static str,
}

impl IsoPalette {
    pub const fn colors(self) -> PaletteColors {
        match self {
            Self::Grey => PaletteColors {
                stroke: "#495057",
                top: "#f8f9fa",
                left: "#dee2e6",
                right: "#e9ecef",
                text: "#343a40",
            },
            Self::Dark => PaletteColors {
                stroke: "#212529",
                top: "#495057",
                left: "#212529",
                right: "#343a40",
                text: "#f8f9fa",
            },
            Self::Orange => PaletteColors {
                stroke: "#d9480f",
                top: "#fff4e6",
                left: "#ff922b",
                right: "#ffc078",
                text: "#d9480f",
            },
            Self::Blue => PaletteColors {
                stroke: "#1971c2",
                top: "#e7f5ff",
                left: "#74c0fc",
                right: "#a5d8ff",
                text: "#1971c2",
            },
            Self::Purple => PaletteColors {
                stroke: "#862e9c",
                top: "#f8f0fc",
                left: "#da77f2",
                right: "#eebefa",
                text: "#862e9c",
            },
            Self::Green => PaletteColors {
                stroke: "#2b8a3e",
                top: "#ebfbee",
                left: "#69db7c",
                right: "#b2f2bb",
                text: "#2b8a3e",
            },
            Self::Red => PaletteColors {
                stroke: "#c92a2a",
                top: "#fff5f5",
                left: "#ff8787",
                right: "#ffc9c9",
                text: "#c92a2a",
            },
            Self::Yellow => PaletteColors {
                stroke: "#e67700",
                top: "#fff9db",
                left: "#ffd43b",
                right: "#ffec99",
                text: "#e67700",
            },
            Self::Cyan => PaletteColors {
                stroke: "#0b7285",
                top: "#e3fafc",
                left: "#66d9e8",
                right: "#99e9f2",
                text: "#0b7285",
            },
            Self::Pink => PaletteColors {
                stroke: "#ae3ec9",
                top: "#f3d9fa",
                left: "#cc5de8",
                right: "#e599f7",
                text: "#ae3ec9",
            },
        }
    }
}

/// Metadata stamped into Excalidraw `customData` so dragging ANY element of a procedural
/// node identifies the owning draggable node and lets Rust snap it back onto the iso grid.
#[derive(Debug, Clone)]
pub struct NodeTag<'a> {
    pub node_id: &'a str,
    pub zone: &'a str,
    pub anchor: IsoCoord,
    pub world_origin: ScreenPoint,
    pub group_id: String,
}

impl<'a> NodeTag<'a> {
    pub fn new(node_id: &'a str, zone: &'a str, anchor: IsoCoord, world_origin: ScreenPoint) -> Self {
        Self {
            node_id,
            zone,
            anchor,
            world_origin,
            group_id: format!("iso_node_{node_id}"),
        }
    }

    pub fn screen_origin(&self) -> ScreenPoint {
        self.anchor.project_from(self.world_origin)
    }

    pub fn custom_data(&self, part_kind: &str) -> Value {
        let so = self.screen_origin();
        json!({
            "anvilViz": true,
            "procedural": true,
            "nodeId": self.node_id,
            "zone": self.zone,
            "partKind": part_kind,
            "anchorCell": { "x": self.anchor.x, "y": self.anchor.y, "z": self.anchor.z },
            "screenOrigin": { "x": so.x, "y": so.y },
        })
    }
}

/// Houdini-style procedural geometry builder emitting exact isometric Excalidraw v2 polygons.
pub struct IsoSopBuilder<'a> {
    tag: NodeTag<'a>,
    elements: Vec<Value>,
    seq: usize,
}

impl<'a> IsoSopBuilder<'a> {
    pub fn new(tag: NodeTag<'a>) -> Self {
        Self {
            tag,
            elements: Vec::new(),
            seq: 0,
        }
    }

    pub fn finish(self) -> Vec<Value> {
        self.elements
    }

    fn pt(&self, local_x: f64, local_y: f64, local_z: f64) -> ScreenPoint {
        self.tag
            .anchor
            .add(local_x, local_y, local_z)
            .project_from(self.tag.world_origin)
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("sop_{}_{}_{}", self.tag.node_id, prefix, self.seq)
    }

    /// Procedural isometric prism (`w` cells along `+x`, `d` cells along `+y`, `h` cells along `+z`).
    /// Emits left, right, and top shaded faces in exact painter's order.
    #[allow(clippy::too_many_arguments)]
    pub fn iso_box(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
        opacity: u8,
        stroke_style: &str,
    ) -> &mut Self {
        let c = palette.colors();

        // 8 corners of the box in world screen space
        let p000 = self.pt(x, y, z);
        let p100 = self.pt(x + w, y, z);
        let p110 = self.pt(x + w, y + d, z);
        let p010 = self.pt(x, y + d, z);

        let p001 = self.pt(x, y, z + h);
        let p101 = self.pt(x + w, y, z + h);
        let p111 = self.pt(x + w, y + d, z + h);
        let p011 = self.pt(x, y + d, z + h);

        // Front-left face (y = y + d, faces toward viewer-left: p010 -> p110 -> p111 -> p011)
        let _ = p000;
        let id_l = self.next_id("box_l");
        self.elements.push(make_poly(
            &id_l,
            &[p010, p110, p111, p011],
            c.stroke,
            c.left,
            opacity,
            stroke_style,
            &self.tag,
            "iso_box_left",
        ));

        // Front-right face (x = x + w, faces toward viewer-right: p100 -> p110 -> p111 -> p101)
        let id_r = self.next_id("box_r");
        self.elements.push(make_poly(
            &id_r,
            &[p100, p110, p111, p101],
            c.stroke,
            c.right,
            opacity,
            stroke_style,
            &self.tag,
            "iso_box_right",
        ));

        // Top face (z = z + h: p001 -> p101 -> p111 -> p011)
        let id_t = self.next_id("box_t");
        self.elements.push(make_poly(
            &id_t,
            &[p001, p101, p111, p011],
            c.stroke,
            c.top,
            opacity,
            stroke_style,
            &self.tag,
            "iso_box_top",
        ));
        self
    }

    /// Procedural isometric floor slab (`h = 0.6` cells thick).
    pub fn floor(&mut self, x: f64, y: f64, z: f64, w: f64, d: f64, palette: IsoPalette) -> &mut Self {
        self.iso_box(x, y, z, w, d, 0.6, palette, 96, "solid")
    }

    /// Procedural isometric conveyor belt along `+x` with directional flow arrow on top.
    pub fn belt_x(&mut self, x: f64, y: f64, z: f64, length: f64, width: f64, palette: IsoPalette) -> &mut Self {
        self.iso_box(x, y, z, length, width, 0.65, palette, 98, "solid");
        let a = self.pt(x + 1.0, y + width * 0.5, z + 0.68);
        let b = self.pt(x + length - 1.0, y + width * 0.5, z + 0.68);
        let id = self.next_id("belt_arr");
        let arr_color = if palette == IsoPalette::Dark {
            "#f8f9fa"
        } else {
            palette.colors().stroke
        };
        self.elements
            .push(make_iso_arrow(&id, a, b, arr_color, "solid", &self.tag, "iso_belt_arrow"));
        self
    }

    /// Back walls + interior floor of a hollow isometric crate (drawn BEFORE items inside!).
    #[allow(clippy::too_many_arguments)]
    pub fn crate_back(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
    ) -> &mut Self {
        let wall = 0.55;
        // Interior base slab
        self.iso_box(x, y, z, w, d, 0.45, palette, 92, "solid");
        // Back-left wall (x = x..x+wall, y = y..y+d)
        self.iso_box(x, y, z + 0.45, wall, d, h, palette, 96, "solid");
        // Back-right wall (x = x..x+w, y = y..y+wall)
        self.iso_box(x, y, z + 0.45, w, wall, h, palette, 96, "solid");
        self
    }

    /// Front lip walls of a hollow isometric crate (drawn AFTER items inside so slabs sit INSIDE!).
    #[allow(clippy::too_many_arguments)]
    pub fn crate_front(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
    ) -> &mut Self {
        let wall = 0.55;
        let front_h = h * 0.62;
        // Front-left wall (y = y+d-wall..y+d)
        self.iso_box(x, y + d - wall, z + 0.45, w, wall, front_h, palette, 86, "solid");
        // Front-right wall (x = x+w-wall..x+w)
        self.iso_box(x + w - wall, y, z + 0.45, wall, d, front_h, palette, 86, "solid");
        self
    }

    /// Procedural isometric slicing cutoff plane (dashed crimson/orange diamond right between
    /// burst #N's top slab and burst #(N+1)'s bottom slab!).
    pub fn cutoff_plane(&mut self, x: f64, y: f64, z: f64, w: f64, d: f64, label: &str) -> &mut Self {
        let p00 = self.pt(x - 0.6, y - 0.6, z);
        let p10 = self.pt(x + w + 0.6, y - 0.6, z);
        let p11 = self.pt(x + w + 0.6, y + d + 0.6, z);
        let p01 = self.pt(x - 0.6, y + d + 0.6, z);
        let id = self.next_id("cutoff_plane");
        self.elements.push(make_poly(
            &id,
            &[p00, p10, p11, p01],
            "#e03131",
            "#ffe3e3",
            68,
            "dashed",
            &self.tag,
            "cutoff_plane",
        ));

        let lbl_pt = self.pt(x + w + 1.0, y + 0.2, z + 0.1);
        self.label_at_screen(lbl_pt.x, lbl_pt.y - 6.0, label, 10.5, "#c92a2a", 100);
        self
    }

    /// Procedural struck-out slab (red X across top face, e.g. cancelled/failed item).
    #[allow(clippy::too_many_arguments)]
    pub fn struck_slab(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
    ) -> &mut Self {
        self.iso_box(x, y, z, w, d, h, palette, 82, "solid");
        let a1 = self.pt(x + 0.3, y + 0.3, z + h + 0.05);
        let b1 = self.pt(x + w - 0.3, y + d - 0.3, z + h + 0.05);
        let a2 = self.pt(x + w - 0.3, y + 0.3, z + h + 0.05);
        let b2 = self.pt(x + 0.3, y + d - 0.3, z + h + 0.05);
        let id1 = self.next_id("strike_1");
        let id2 = self.next_id("strike_2");
        self.elements
            .push(make_iso_segment(&id1, a1, b1, "#e03131", "solid", 2, &self.tag, "strike"));
        self.elements
            .push(make_iso_segment(&id2, a2, b2, "#e03131", "solid", 2, &self.tag, "strike"));
        self
    }

    /// Procedural isometric text label placed at local `(x, y, z)` cell coordinate.
    pub fn label(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        text: &str,
        font_size: f64,
        color: &str,
    ) -> &mut Self {
        let p = self.pt(x, y, z);
        self.label_at_screen(p.x, p.y, text, font_size, color, 100)
    }

    pub fn label_at_screen(
        &mut self,
        x: f64,
        y: f64,
        text: &str,
        font_size: f64,
        color: &str,
        opacity: u8,
    ) -> &mut Self {
        let id = self.next_id("lbl");
        self.elements
            .push(make_node_text(&id, x, y, text, font_size, color, opacity, &self.tag));
        self
    }

    /// Procedural isometric rounded status pill attached to this node.
    #[allow(clippy::too_many_arguments)]
    pub fn pill(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        width: f64,
        height: f64,
        text: &str,
        palette: IsoPalette,
    ) -> &mut Self {
        let p = self.pt(x, y, z);
        let c = palette.colors();
        let rect_id = self.next_id("pill");
        let seed = stable_hash(&rect_id) as u32;
        self.elements.push(json!({
            "id": rect_id,
            "type": "rectangle",
            "x": p.x,
            "y": p.y,
            "width": width,
            "height": height,
            "angle": 0,
            "strokeColor": c.stroke,
            "backgroundColor": c.top,
            "fillStyle": "solid",
            "strokeWidth": 1.5,
            "strokeStyle": "solid",
            "roughness": 1,
            "opacity": 95,
            "groupIds": [&self.tag.group_id],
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
            "customData": self.tag.custom_data("pill"),
        }));
        self.label_at_screen(p.x + 8.0, p.y + 7.0, text, 10.5, c.text, 100)
    }

    /// Procedural dashed arrow between two local iso coordinates.
    pub fn arrow(
        &mut self,
        from: IsoCoord,
        to: IsoCoord,
        color: &str,
        stroke_style: &str,
    ) -> &mut Self {
        let a = self.pt(from.x, from.y, from.z);
        let b = self.pt(to.x, to.y, to.z);
        let id = self.next_id("arr");
        self.elements
            .push(make_iso_arrow(&id, a, b, color, stroke_style, &self.tag, "arrow"));
        self
    }
}

/// Generate a subtle locked background isometric diamond lattice grid so the user can
/// visually see the exact snap cells while dragging nodes around Excalidraw!
pub fn generate_iso_reference_grid(
    world_origin: ScreenPoint,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    step: i32,
) -> Vec<Value> {
    let step = step.max(1);
    let mut out = Vec::new();

    let mut x = min_x;
    while x <= max_x {
        let a = IsoCoord::new(x as f64, min_y as f64, 0.0).project_from(world_origin);
        let b = IsoCoord::new(x as f64, max_y as f64, 0.0).project_from(world_origin);
        let major = x % (step * 4) == 0;
        out.push(make_grid_line(
            &format!("iso_grid_x_{x}"),
            a,
            b,
            if major { "#ced4da" } else { "#e9ecef" },
            if major { 55 } else { 38 },
        ));
        x += step;
    }

    let mut y = min_y;
    while y <= max_y {
        let a = IsoCoord::new(min_x as f64, y as f64, 0.0).project_from(world_origin);
        let b = IsoCoord::new(max_x as f64, y as f64, 0.0).project_from(world_origin);
        let major = y % (step * 4) == 0;
        out.push(make_grid_line(
            &format!("iso_grid_y_{y}"),
            a,
            b,
            if major { "#ced4da" } else { "#e9ecef" },
            if major { 55 } else { 38 },
        ));
        y += step;
    }

    out
}

/// Generate a connector arrow linking two world-space iso coordinates (e.g. moving dynamically
/// whenever the user drags & snaps one of the connected floors!).
pub fn make_world_connector(
    id: &str,
    from: IsoCoord,
    to: IsoCoord,
    world_origin: ScreenPoint,
    color: &str,
    stroke_style: &str,
) -> Value {
    let a = from.project_from(world_origin);
    let b = to.project_from(world_origin);
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "arrow",
        "x": a.x,
        "y": a.y,
        "width": dx.abs(),
        "height": dy.abs(),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 2,
        "strokeStyle": stroke_style,
        "roughness": 1,
        "opacity": 85,
        "groupIds": [],
        "frameId": null,
        "roundness": { "type": 2 },
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(29).max(1),
        "isDeleted": false,
        "boundElements": [],
        "updated": 1700000000000_i64,
        "link": null,
        "locked": true,
        "points": [[0.0, 0.0], [dx, dy]],
        "lastCommittedPoint": null,
        "startBinding": null,
        "endBinding": null,
        "startArrowhead": null,
        "endArrowhead": "arrow",
        "elbowed": false,
        "customData": { "anvilViz": true, "procedural": true, "zone": "connector" }
    })
}

fn make_grid_line(id: &str, a: ScreenPoint, b: ScreenPoint, color: &str, opacity: u8) -> Value {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "line",
        "x": a.x,
        "y": a.y,
        "width": dx.abs(),
        "height": dy.abs(),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 1,
        "strokeStyle": "solid",
        "roughness": 0,
        "opacity": opacity,
        "groupIds": [],
        "frameId": null,
        "roundness": null,
        "seed": seed.max(1),
        "version": 1,
        "versionNonce": seed.wrapping_mul(11).max(1),
        "isDeleted": false,
        "boundElements": [],
        "updated": 1700000000000_i64,
        "link": null,
        "locked": true,
        "points": [[0.0, 0.0], [dx, dy]],
        "lastCommittedPoint": null,
        "startBinding": null,
        "endBinding": null,
        "startArrowhead": null,
        "endArrowhead": null,
        "customData": { "anvilViz": true, "procedural": true, "zone": "iso_grid" }
    })
}

#[allow(clippy::too_many_arguments)]
fn make_poly(
    id: &str,
    corners: &[ScreenPoint],
    stroke: &str,
    fill: &str,
    opacity: u8,
    stroke_style: &str,
    tag: &NodeTag<'_>,
    part_kind: &str,
) -> Value {
    let p0 = corners[0];
    let mut min_dx = 0.0_f64;
    let mut max_dx = 0.0_f64;
    let mut min_dy = 0.0_f64;
    let mut max_dy = 0.0_f64;

    let mut pts: Vec<Value> = Vec::with_capacity(corners.len() + 1);
    for c in corners {
        let dx = c.x - p0.x;
        let dy = c.y - p0.y;
        min_dx = min_dx.min(dx);
        max_dx = max_dx.max(dx);
        min_dy = min_dy.min(dy);
        max_dy = max_dy.max(dy);
        pts.push(json!([dx, dy]));
    }
    // Close the polygon loop
    pts.push(json!([0.0, 0.0]));

    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "line",
        "x": p0.x,
        "y": p0.y,
        "width": (max_dx - min_dx).abs(),
        "height": (max_dy - min_dy).abs(),
        "angle": 0,
        "strokeColor": stroke,
        "backgroundColor": fill,
        "fillStyle": "solid",
        "strokeWidth": 1.5,
        "strokeStyle": stroke_style,
        "roughness": 1,
        "opacity": opacity.min(100),
        "groupIds": [&tag.group_id],
        "frameId": null,
        "roundness": null,
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(31).max(1),
        "isDeleted": false,
        "boundElements": [],
        "updated": 1700000000000_i64,
        "link": null,
        "locked": false,
        "polygon": true,
        "points": pts,
        "lastCommittedPoint": null,
        "startBinding": null,
        "endBinding": null,
        "startArrowhead": null,
        "endArrowhead": null,
        "customData": tag.custom_data(part_kind),
    })
}

#[allow(clippy::too_many_arguments)]
fn make_iso_arrow(
    id: &str,
    a: ScreenPoint,
    b: ScreenPoint,
    color: &str,
    stroke_style: &str,
    tag: &NodeTag<'_>,
    part_kind: &str,
) -> Value {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "arrow",
        "x": a.x,
        "y": a.y,
        "width": dx.abs(),
        "height": dy.abs(),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 2,
        "strokeStyle": stroke_style,
        "roughness": 0,
        "opacity": 95,
        "groupIds": [&tag.group_id],
        "frameId": null,
        "roundness": null,
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(37).max(1),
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
        "endArrowhead": "arrow",
        "elbowed": false,
        "customData": tag.custom_data(part_kind),
    })
}

#[allow(clippy::too_many_arguments)]
fn make_iso_segment(
    id: &str,
    a: ScreenPoint,
    b: ScreenPoint,
    color: &str,
    stroke_style: &str,
    stroke_width: u8,
    tag: &NodeTag<'_>,
    part_kind: &str,
) -> Value {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let seed = stable_hash(id) as u32;
    json!({
        "id": id,
        "type": "line",
        "x": a.x,
        "y": a.y,
        "width": dx.abs(),
        "height": dy.abs(),
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": stroke_width,
        "strokeStyle": stroke_style,
        "roughness": 1,
        "opacity": 100,
        "groupIds": [&tag.group_id],
        "frameId": null,
        "roundness": null,
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(41).max(1),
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
        "customData": tag.custom_data(part_kind),
    })
}

#[allow(clippy::too_many_arguments)]
fn make_node_text(
    id: &str,
    x: f64,
    y: f64,
    text: &str,
    font_size: f64,
    color: &str,
    opacity: u8,
    tag: &NodeTag<'_>,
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

    json!({
        "id": id,
        "type": "text",
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "angle": 0,
        "strokeColor": color,
        "backgroundColor": "transparent",
        "fillStyle": "solid",
        "strokeWidth": 2,
        "strokeStyle": "solid",
        "roughness": 0,
        "opacity": opacity.min(100),
        "groupIds": [&tag.group_id],
        "frameId": null,
        "roundness": null,
        "seed": seed.max(1),
        "version": 2,
        "versionNonce": seed.wrapping_mul(17).max(1),
        "isDeleted": false,
        "boundElements": [],
        "updated": 1700000000000_i64,
        "link": null,
        "locked": false,
        "text": text,
        "originalText": text,
        "fontSize": font_size,
        "fontFamily": 3,
        "textAlign": "left",
        "verticalAlign": "top",
        "containerId": null,
        "autoResize": true,
        "lineHeight": 1.25,
        "customData": tag.custom_data("label"),
    })
}

fn stable_hash(input: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
