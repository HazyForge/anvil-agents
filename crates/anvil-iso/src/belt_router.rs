use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::grid::IsoCoord;
use crate::render_ir::{BeltChevronStyle, BeltRailStyle, InspectInfo, IsoDir, RenderPrimitive};
use crate::sop::IsoPalette;

/// Axis-aligned keep-out footprint on the isometric `(x, y)` floor plane.
#[derive(Debug, Clone)]
pub struct ObstacleRect {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub d: f64,
    /// Extra safety margin (in iso cells) kept clear around the footprint.
    pub pad: f64,
}

/// Port connection point where a procedural belt starts or terminates.
#[derive(Debug, Clone, Copy)]
pub struct BeltTerminal {
    /// Exact world `(x, y, z)` anchor on the dock/port face.
    pub anchor: IsoCoord,
    /// Outward direction away from the owning building (`PosX`, `NegX`, `PosY`, `NegY`).
    pub dir: IsoDir,
    /// Mandatory straight clearance stub (cells) extending outward before the first bend.
    pub stub_len: f64,
}

/// Declarative specification for one procedural conveyor belt to route across the factory floor.
#[derive(Debug, Clone)]
pub struct BeltSpec {
    pub id: String,
    pub node_id: String,
    pub route_key: String,
    /// Belts with the same `shared_group` (e.g. `"project_manifold"`) automatically share a common
    /// procedural trunk/spine and branch cleanly off to each destination; distinct groups repel into
    /// separate parallel lanes.
    pub shared_group: Option<String>,
    pub width: f64,
    pub palette: IsoPalette,
    pub rail_style: BeltRailStyle,
    pub chevron_style: BeltChevronStyle,
    pub active_flow: bool,
    pub label: Option<String>,
    pub start: BeltTerminal,
    pub end: BeltTerminal,
    pub inspect: Option<InspectInfo>,
}

/// One procedurally routed belt plus its exact 3D top-surface centerline for carrying items.
#[derive(Debug, Clone)]
pub struct RoutedBelt {
    pub spec: BeltSpec,
    /// Floor-level waypoints emitted to `RenderPrimitive::BeltRun`.
    pub waypoints: Vec<IsoCoord>,
    /// Elevated 3D surface centerline (`z = belt_z + SURFACE_Z_OFFSET`) that items ride on top of.
    pub carry_surface: Vec<IsoCoord>,
    pub bend_count: usize,
    pub crossings: usize,
}

/// Complete procedurally routed conveyor network for a single rendered frame.
#[derive(Debug, Clone, Default)]
pub struct BeltNetwork {
    pub belts: Vec<RoutedBelt>,
    by_id: HashMap<String, usize>,
    by_route_key: HashMap<String, usize>,
}

/// Height above belt base `z` where parcels rest cleanly on the belt rollers.
pub const BELT_SURFACE_Z_OFFSET: f64 = 0.56;
/// Vertical bridge lift when two distinct belts must cross perpendicularly.
pub const BRIDGE_LIFT_Z: f64 = 0.58;

impl BeltNetwork {
    /// Emit all routed belts as `RenderPrimitive::BeltRun` primitives.
    pub fn into_primitives(&self) -> Vec<RenderPrimitive> {
        self.belts
            .iter()
            .map(|b| RenderPrimitive::BeltRun {
                id: b.spec.id.clone(),
                node_id: b.spec.node_id.clone(),
                route_key: b.spec.route_key.clone(),
                waypoints: b.waypoints.clone(),
                width: b.spec.width,
                palette: b.spec.palette,
                rail_style: b.spec.rail_style,
                chevron_style: b.spec.chevron_style,
                active_flow: b.spec.active_flow,
                label: b.spec.label.clone(),
                inspect: b.spec.inspect.clone(),
            })
            .collect()
    }

    pub fn by_id(&self, id: &str) -> Option<&RoutedBelt> {
        self.by_id.get(id).map(|&i| &self.belts[i])
    }

    pub fn by_route_key(&self, key: &str) -> Option<&RoutedBelt> {
        self.by_route_key.get(key).map(|&i| &self.belts[i])
    }

    /// Build a continuous 3D surface path along a single routed belt (without a splitter hub),
    /// seamlessly stitching source dock center, belt carry surface, corners, bridges, and destination dock.
    pub fn direct_carry_path(
        &self,
        origin: IsoCoord,
        belt_id: &str,
        dock_center: IsoCoord,
    ) -> Vec<IsoCoord> {
        let mut pts: Vec<IsoCoord> = vec![origin];
        if let Some(belt) = self.by_id(belt_id) {
            pts.extend(belt.carry_surface.iter().copied());
        }
        pts.push(dock_center);
        simplify_surface_path(pts)
    }

    /// Build a continuous 3D surface path for an item riding across one or more routed belts,
    /// seamlessly stitching port anchors, splitter centers, corners, and overpass bridges.
    pub fn carry_path(
        &self,
        origin: IsoCoord,
        trunk_id: &str,
        hub_center: IsoCoord,
        branch_id: &str,
        dock_center: IsoCoord,
    ) -> (Vec<IsoCoord>, usize) {
        let mut pts: Vec<IsoCoord> = vec![origin];
        if let Some(trunk) = self.by_id(trunk_id) {
            pts.extend(trunk.carry_surface.iter().copied());
        }
        pts.push(hub_center);
        let dedup_prefix = simplify_surface_path(pts);
        let splitter_idx = dedup_prefix.len().saturating_sub(1);

        let mut full = dedup_prefix;
        if let Some(branch) = self.by_id(branch_id) {
            full.extend(branch.carry_surface.iter().copied());
        }
        full.push(dock_center);

        // Simplify strictly AFTER splitter_idx so splitter_idx remains exact!
        let tail = simplify_surface_path(full[splitter_idx..].to_vec());
        let mut combined = full[..splitter_idx].to_vec();
        combined.extend(tail);
        (combined, splitter_idx)
    }

    /// Sample exact 3D `(x, y, z)` coordinates at distance `dist` along any carry surface path.
    pub fn sample_surface(path: &[IsoCoord], dist: f64) -> IsoCoord {
        if path.is_empty() {
            return IsoCoord::new(0.0, 0.0, 0.0);
        }
        if path.len() == 1 || dist <= 0.0 {
            return path[0];
        }
        let mut acc = 0.0;
        for pair in path.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let seg = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2) + (b.z - a.z).powi(2)).sqrt();
            if acc + seg >= dist && seg > 1e-6 {
                let u = (dist - acc) / seg;
                return IsoCoord::new(
                    a.x + (b.x - a.x) * u,
                    a.y + (b.y - a.y) * u,
                    a.z + (b.z - a.z) * u,
                );
            }
            acc += seg;
        }
        *path.last().unwrap()
    }
}

/// Deterministic orthogonal grid A* conveyor router (PCB / Factorio style).
///
/// Routes all belts cleanly around obstacles, packs distinct route types into parallel
/// non-overlapping lanes, shares procedural trunks across belts in the same `shared_group`,
/// lifts unavoidable 90° crossings into 3D bridges, and emits exact carry-surface paths.
pub struct BeltRouter {
    obstacles: Vec<ObstacleRect>,
    requests: Vec<BeltSpec>,
}

impl Default for BeltRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl BeltRouter {
    pub fn new() -> Self {
        Self {
            obstacles: Vec::new(),
            requests: Vec::new(),
        }
    }

    pub fn add_obstacle(&mut self, obstacle: ObstacleRect) {
        self.obstacles.push(obstacle);
    }

    pub fn add_belt(&mut self, spec: BeltSpec) {
        self.requests.push(spec);
    }

    pub fn route_all(self) -> BeltNetwork {
        if self.requests.is_empty() {
            return BeltNetwork::default();
        }

        // 1. Compute dynamic integer grid bounds with generous perimeter margin so belts can always
        //    extend or detour cleanly around any user-dragged building layout.
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for ob in &self.obstacles {
            min_x = min_x.min(ob.x - ob.pad);
            max_x = max_x.max(ob.x + ob.w + ob.pad);
            min_y = min_y.min(ob.y - ob.pad);
            max_y = max_y.max(ob.y + ob.d + ob.pad);
        }
        for req in &self.requests {
            for term in [req.start, req.end] {
                let tip = terminal_tip(term);
                min_x = min_x.min(term.anchor.x).min(tip.x);
                max_x = max_x.max(term.anchor.x).max(tip.x);
                min_y = min_y.min(term.anchor.y).min(tip.y);
                max_y = max_y.max(term.anchor.y).max(tip.y);
            }
        }

        let gx_min = (min_x.floor() as i32) - 10;
        let gx_max = (max_x.ceil() as i32) + 10;
        let gy_min = (min_y.floor() as i32) - 10;
        let gy_max = (max_y.ceil() as i32) + 10;
        let gw = (gx_max - gx_min + 1).max(4) as usize;
        let gh = (gy_max - gy_min + 1).max(4) as usize;
        let total_cells = gw * gh;

        // 2. Rasterize obstacles + soft 1-cell keep-out halo so belts center naturally in aisles.
        let mut blocked = vec![false; total_cells];
        let mut near_ob = vec![false; total_cells];

        for ob in &self.obstacles {
            let x0 = ((ob.x - ob.pad).floor() as i32).clamp(gx_min, gx_max);
            let x1 = ((ob.x + ob.w + ob.pad).ceil() as i32).clamp(gx_min, gx_max);
            let y0 = ((ob.y - ob.pad).floor() as i32).clamp(gy_min, gy_max);
            let y1 = ((ob.y + ob.d + ob.pad).ceil() as i32).clamp(gy_min, gy_max);
            for gy in y0..=y1 {
                let row = ((gy - gy_min) as usize) * gw;
                for gx in x0..=x1 {
                    blocked[row + (gx - gx_min) as usize] = true;
                }
            }
            let hx0 = (x0 - 1).clamp(gx_min, gx_max);
            let hx1 = (x1 + 1).clamp(gx_min, gx_max);
            let hy0 = (y0 - 1).clamp(gy_min, gy_max);
            let hy1 = (y1 + 1).clamp(gy_min, gy_max);
            for gy in hy0..=hy1 {
                let row = ((gy - gy_min) as usize) * gw;
                for gx in hx0..=hx1 {
                    near_ob[row + (gx - gx_min) as usize] = true;
                }
            }
        }

        // 3. Assign numeric group IDs (`0` = empty; `1..` = distinct shared groups or unique per-belt IDs).
        let mut group_map: HashMap<String, u16> = HashMap::new();
        let mut next_group_id: u16 = 1;
        let mut req_groups: Vec<u16> = Vec::with_capacity(self.requests.len());
        for req in &self.requests {
            let gid = if let Some(ref g) = req.shared_group {
                *group_map.entry(g.clone()).or_insert_with(|| {
                    let id = next_group_id;
                    next_group_id += 1;
                    id
                })
            } else {
                let id = next_group_id;
                next_group_id += 1;
                id
            };
            req_groups.push(gid);
        }

        // Track occupied horizontal, vertical, and corner cells per group ID.
        let mut occ_h = vec![0u16; total_cells];
        let mut occ_v = vec![0u16; total_cells];
        let mut occ_corner = vec![0u16; total_cells];
        let mut group_has_cells: HashMap<u16, bool> = HashMap::new();

        // Pre-allocate A* scratch buffers reused across all nets (zero per-net allocation churn).
        let num_states = total_cells * 4;
        let mut g_score = vec![u32::MAX; num_states];
        let mut parent = vec![u32::MAX; num_states];
        let mut touched: Vec<usize> = Vec::with_capacity(2048);

        let mut net = BeltNetwork::default();

        for (req_idx, spec) in self.requests.into_iter().enumerate() {
            let my_group = req_groups[req_idx];
            let has_group_tracks = *group_has_cells.get(&my_group).unwrap_or(&false);

            let start_tip = terminal_tip(spec.start);
            let end_tip = terminal_tip(spec.end);
            let sx = (start_tip.x.round() as i32).clamp(gx_min + 1, gx_max - 1);
            let sy = (start_tip.y.round() as i32).clamp(gy_min + 1, gy_max - 1);
            let tx = (end_tip.x.round() as i32).clamp(gx_min + 1, gx_max - 1);
            let ty = (end_tip.y.round() as i32).clamp(gy_min + 1, gy_max - 1);

            let start_dir = dir_to_idx(spec.start.dir);
            let end_approach_dir = dir_to_idx(opposite_dir(spec.end.dir));

            // Temporarily clear the start & goal terminal throats so ports flush against buildings are reachable.
            let throat_cells = collect_throat_cells(
                spec.start,
                spec.end,
                sx,
                sy,
                tx,
                ty,
                gx_min,
                gx_max,
                gy_min,
                gy_max,
                gw,
            );
            let mut saved_blocked: Vec<(usize, bool)> = Vec::with_capacity(throat_cells.len());
            for &cidx in &throat_cells {
                saved_blocked.push((cidx, blocked[cidx]));
                blocked[cidx] = false;
            }

            // Reset only touched A* states from previous net.
            for &st in &touched {
                g_score[st] = u32::MAX;
                parent[st] = u32::MAX;
            }
            touched.clear();

            let mut heap: BinaryHeap<AStarNode> = BinaryHeap::new();
            let s_cell = ((sy - gy_min) as usize) * gw + ((sx - gx_min) as usize);
            let s_state = s_cell * 4 + start_dir;
            // Admissible lower-bound step cost for A* heuristic:
            //   - Same-group shared spine step = 4
            //   - Bus-aligned parallel step (exact 3-cell pitch from another net) = 10
            //   - Normal free-floor step = 12
            let min_step: u32 = if has_group_tracks {
                4
            } else if req_idx > 0 {
                10
            } else {
                12
            };
            let init_h = ((sx - tx).abs() + (sy - ty).abs()) as u32 * min_step;
            g_score[s_state] = 0;
            touched.push(s_state);
            heap.push(AStarNode {
                f: init_h,
                g: 0,
                state: s_state as u32,
            });

            let mut found_state: Option<usize> = None;

            while let Some(cur) = heap.pop() {
                let st = cur.state as usize;
                if cur.g > g_score[st] {
                    continue;
                }
                let cell = st / 4;
                let dir = st % 4;
                let cx = gx_min + (cell % gw) as i32;
                let cy = gy_min + (cell / gw) as i32;

                if cx == tx && cy == ty {
                    found_state = Some(st);
                    break;
                }

                for ndir in 0..4usize {
                    // Never 180-degree reverse immediately onto ourselves.
                    if ndir == opposite_idx(dir) {
                        continue;
                    }
                    let (dx, dy) = DIRS[ndir];
                    let nx = cx + dx;
                    let ny = cy + dy;
                    if nx < gx_min || nx > gx_max || ny < gy_min || ny > gy_max {
                        continue;
                    }
                    let ncell = ((ny - gy_min) as usize) * gw + ((nx - gx_min) as usize);
                    if blocked[ncell] {
                        continue;
                    }

                    let is_horiz = ndir == 0 || ndir == 1;
                    let is_goal = nx == tx && ny == ty;
                    let turning = ndir != dir;

                    // Multi-net track separation & same-group spine sharing rules:
                    let same_axis_occ = if is_horiz { occ_h[ncell] } else { occ_v[ncell] };
                    let perp_axis_occ = if is_horiz { occ_v[ncell] } else { occ_h[ncell] };
                    let corner_occ = occ_corner[ncell];

                    // Hard-block parallel overlap with another route group (except exact shared port cell).
                    if same_axis_occ != 0 && same_axis_occ != my_group && !is_goal {
                        continue;
                    }
                    // Hard-block stepping onto another group's corner elbow.
                    if corner_occ != 0 && corner_occ != my_group && !is_goal {
                        continue;
                    }
                    // Only allow crossing another belt perpendicularly when going straight (no turning on top of it).
                    if perp_axis_occ != 0 && perp_axis_occ != my_group && turning && !is_goal {
                        continue;
                    }

                    let mut step_cost: u32 = if same_axis_occ == my_group { 4 } else { 12 };

                    // Strong bend penalty keeps corridors architectural and eliminates staircase zig-zags.
                    if turning {
                        step_cost += 34;
                    }

                    // Prefer entering the destination port straight along its intake axis.
                    if is_goal && ndir != end_approach_dir {
                        step_cost += 28;
                    }

                    // Soft halo around obstacles keeps belts centered down open aisles.
                    if near_ob[ncell] && !is_goal {
                        step_cost += 14;
                    }

                    // High penalty for perpendicular crossings so bridges are used ONLY when topologically forced.
                    if perp_axis_occ != 0 && perp_axis_occ != my_group {
                        step_cost += 320;
                    }

                    // Architectural parallel bus spacing against OTHER groups:
                    //   - dist = 1 (visual rail overlap): strong `+180` repulsion
                    //   - dist = 2 (tight 0.45-cell gap): soft `+32` breathing room
                    //   - dist = 3 (ideal 3-cell Factorio main-bus pitch, clear of dist 1-2): `-2` packing bonus
                    //     so parallel routes bundle tightly and leave open floor space clean for future lanes!
                    if !is_goal && same_axis_occ != my_group {
                        let (px, py) = if is_horiz { (0, 1) } else { (1, 0) };
                        let mut too_close = false;
                        let mut bus_aligned = false;
                        for dist in [1i32, 2i32, 3i32] {
                            for sign in [-1i32, 1i32] {
                                let ax = nx + px * sign * dist;
                                let ay = ny + py * sign * dist;
                                if ax >= gx_min && ax <= gx_max && ay >= gy_min && ay <= gy_max {
                                    let acell =
                                        ((ay - gy_min) as usize) * gw + ((ax - gx_min) as usize);
                                    let a_same =
                                        if is_horiz { occ_h[acell] } else { occ_v[acell] };
                                    let a_corner = occ_corner[acell];
                                    let other_occ = (a_same != 0 && a_same != my_group)
                                        || (a_corner != 0 && a_corner != my_group);
                                    if other_occ {
                                        if dist == 1 {
                                            step_cost += 180;
                                            too_close = true;
                                        } else if dist == 2 {
                                            step_cost += 32;
                                            too_close = true;
                                        } else if dist == 3 && a_same != 0 && a_same != my_group {
                                            bus_aligned = true;
                                        }
                                    }
                                }
                            }
                        }
                        if bus_aligned && !too_close {
                            step_cost = step_cost.saturating_sub(2);
                        }
                    }

                    let ng = cur.g.saturating_add(step_cost);
                    let nstate = ncell * 4 + ndir;
                    if ng < g_score[nstate] {
                        if g_score[nstate] == u32::MAX {
                            touched.push(nstate);
                        }
                        g_score[nstate] = ng;
                        parent[nstate] = st as u32;
                        let h = ((nx - tx).abs() + (ny - ty).abs()) as u32 * min_step;
                        heap.push(AStarNode {
                            f: ng.saturating_add(h),
                            g: ng,
                            state: nstate as u32,
                        });
                    }
                }
            }

            // Restore blocked map after this net's search.
            for (cidx, prev) in saved_blocked {
                blocked[cidx] = prev;
            }

            // Reconstruct grid path (or orthogonal fallback if completely enclosed by user drag).
            let grid_cells: Vec<(i32, i32)> = if let Some(goal_st) = found_state {
                let mut rev: Vec<(i32, i32)> = Vec::new();
                let mut st = goal_st;
                loop {
                    let cell = st / 4;
                    let cx = gx_min + (cell % gw) as i32;
                    let cy = gy_min + (cell / gw) as i32;
                    rev.push((cx, cy));
                    let p = parent[st];
                    if p == u32::MAX {
                        break;
                    }
                    st = p as usize;
                }
                rev.reverse();
                rev
            } else {
                // Graceful fallback: clean 2-segment orthogonal L-route
                vec![(sx, sy), (tx, sy), (tx, ty)]
            };

            // Stamp this net's cells into the occupancy grid and detect any forced 90° crossings!
            let mut crossings = 0usize;
            let mut crossing_indices: Vec<usize> = Vec::new();

            for i in 0..grid_cells.len() {
                let (cx, cy) = grid_cells[i];
                if cx < gx_min || cx > gx_max || cy < gy_min || cy > gy_max {
                    continue;
                }
                let cell = ((cy - gy_min) as usize) * gw + ((cx - gx_min) as usize);
                let prev = i.checked_sub(1).and_then(|j| grid_cells.get(j)).copied();
                let next = grid_cells.get(i + 1).copied();

                let in_h = prev.is_some_and(|(px, _)| px != cx);
                let out_h = next.is_some_and(|(nx, _)| nx != cx);
                let in_v = prev.is_some_and(|(_, py)| py != cy);
                let out_v = next.is_some_and(|(_, ny)| ny != cy);
                let is_corner = (in_h && out_v) || (in_v && out_h);

                if is_corner {
                    if occ_corner[cell] == 0 {
                        occ_corner[cell] = my_group;
                    }
                    if occ_h[cell] == 0 {
                        occ_h[cell] = my_group;
                    }
                    if occ_v[cell] == 0 {
                        occ_v[cell] = my_group;
                    }
                } else if in_h || out_h {
                    if occ_v[cell] != 0 && occ_v[cell] != my_group {
                        crossings += 1;
                        crossing_indices.push(i);
                    }
                    if occ_h[cell] == 0 {
                        occ_h[cell] = my_group;
                    }
                } else if in_v || out_v {
                    if occ_h[cell] != 0 && occ_h[cell] != my_group {
                        crossings += 1;
                        crossing_indices.push(i);
                    }
                    if occ_v[cell] == 0 {
                        occ_v[cell] = my_group;
                    }
                }
            }
            group_has_cells.insert(my_group, true);

            // Convert grid cells into exact world-space orthogonal waypoints stitched seamlessly to start & end ports,
            // with 3D bridge elevation (`z = BRIDGE_LIFT_Z`) across any unavoidable perpendicular crossing!
            let base_z = spec.start.anchor.z;
            let raw_3d = build_world_waypoints(
                spec.start,
                spec.end,
                &grid_cells,
                &crossing_indices,
                base_z,
            );
            let waypoints = simplify_surface_path(raw_3d);
            let carry_surface: Vec<IsoCoord> = waypoints
                .iter()
                .map(|p| IsoCoord::new(p.x, p.y, p.z + BELT_SURFACE_Z_OFFSET))
                .collect();
            let bend_count = waypoints.len().saturating_sub(2);

            let idx = net.belts.len();
            net.by_id.insert(spec.id.clone(), idx);
            net.by_route_key.insert(spec.route_key.clone(), idx);
            net.belts.push(RoutedBelt {
                spec,
                waypoints,
                carry_surface,
                bend_count,
                crossings,
            });
        }

        net
    }
}

const DIRS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

fn dir_to_idx(d: IsoDir) -> usize {
    match d {
        IsoDir::PosX => 0,
        IsoDir::NegX => 1,
        IsoDir::PosY => 2,
        IsoDir::NegY => 3,
    }
}

fn opposite_dir(d: IsoDir) -> IsoDir {
    match d {
        IsoDir::PosX => IsoDir::NegX,
        IsoDir::NegX => IsoDir::PosX,
        IsoDir::PosY => IsoDir::NegY,
        IsoDir::NegY => IsoDir::PosY,
    }
}

fn opposite_idx(d: usize) -> usize {
    match d {
        0 => 1,
        1 => 0,
        2 => 3,
        _ => 2,
    }
}

fn terminal_tip(term: BeltTerminal) -> IsoCoord {
    let (dx, dy) = DIRS[dir_to_idx(term.dir)];
    IsoCoord::new(
        term.anchor.x + (dx as f64) * term.stub_len,
        term.anchor.y + (dy as f64) * term.stub_len,
        term.anchor.z,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_throat_cells(
    start: BeltTerminal,
    end: BeltTerminal,
    sx: i32,
    sy: i32,
    tx: i32,
    ty: i32,
    gx_min: i32,
    gx_max: i32,
    gy_min: i32,
    gy_max: i32,
    gw: usize,
) -> Vec<usize> {
    let mut cells = Vec::new();
    let mut push_cell = |x: i32, y: i32| {
        if x >= gx_min && x <= gx_max && y >= gy_min && y <= gy_max {
            let idx = ((y - gy_min) as usize) * gw + ((x - gx_min) as usize);
            if !cells.contains(&idx) {
                cells.push(idx);
            }
        }
    };
    push_cell(sx, sy);
    push_cell(tx, ty);

    for term in [start, end] {
        let (dx, dy) = DIRS[dir_to_idx(term.dir)];
        let steps = (term.stub_len.ceil() as i32).max(1);
        for s in 0..=steps {
            let x = (term.anchor.x + (dx * s) as f64).round() as i32;
            let y = (term.anchor.y + (dy * s) as f64).round() as i32;
            push_cell(x, y);
        }
    }
    cells
}

fn build_world_waypoints(
    start: BeltTerminal,
    end: BeltTerminal,
    grid_cells: &[(i32, i32)],
    crossing_indices: &[usize],
    base_z: f64,
) -> Vec<IsoCoord> {
    if grid_cells.is_empty() {
        return vec![
            IsoCoord::new(start.anchor.x, start.anchor.y, base_z),
            IsoCoord::new(end.anchor.x, end.anchor.y, base_z),
        ];
    }

    // Convert integer grid cells to world points, then snap the initial & final straight runs
    // onto the exact fractional terminal coordinates (always within <= 0.5 cells) so belts
    // leave and enter ports along pure straight runs without tiny 0.2-cell micro-doglegs!
    let mut pts: Vec<IsoCoord> = grid_cells
        .iter()
        .enumerate()
        .map(|(i, &(gx, gy))| {
            let z = if crossing_indices.contains(&i) {
                base_z + BRIDGE_LIFT_Z
            } else {
                base_z
            };
            IsoCoord::new(gx as f64, gy as f64, z)
        })
        .collect();

    let n = pts.len();
    let start_horiz = matches!(start.dir, IsoDir::PosX | IsoDir::NegX);
    let end_horiz = matches!(end.dir, IsoDir::PosX | IsoDir::NegX);

    // Count how many leading cells stay aligned along `start.dir`
    let (s0x, s0y) = grid_cells[0];
    let mut lead_end = 0usize;
    while lead_end < n && !crossing_indices.contains(&lead_end) {
        let same_lane = if start_horiz {
            grid_cells[lead_end].1 == s0y
        } else {
            grid_cells[lead_end].0 == s0x
        };
        if !same_lane {
            break;
        }
        lead_end += 1;
    }

    // Count how many trailing cells stay aligned along `end.dir`
    let (e0x, e0y) = grid_cells[n - 1];
    let mut trail_start = n;
    while trail_start > 0 && !crossing_indices.contains(&(trail_start - 1)) {
        let same_lane = if end_horiz {
            grid_cells[trail_start - 1].1 == e0y
        } else {
            grid_cells[trail_start - 1].0 == e0x
        };
        if !same_lane {
            break;
        }
        trail_start -= 1;
    }

    // Apply fractional snap to leading straight run (only when <= 0.55 cells from grid line)
    if start_horiz {
        if (start.anchor.y - s0y as f64).abs() <= 0.55 {
            for p in &mut pts[..lead_end] {
                p.y = start.anchor.y;
            }
        }
    } else if (start.anchor.x - s0x as f64).abs() <= 0.55 {
        for p in &mut pts[..lead_end] {
            p.x = start.anchor.x;
        }
    }

    // Apply fractional snap to trailing straight run (avoiding conflict if single straight run)
    let single_aligned_run = lead_end == n && trail_start == 0 && start_horiz == end_horiz;
    if !single_aligned_run {
        let t_lo = if start_horiz == end_horiz {
            trail_start.max(lead_end)
        } else {
            trail_start
        };
        if end_horiz {
            if (end.anchor.y - e0y as f64).abs() <= 0.55 {
                for p in &mut pts[t_lo..n] {
                    p.y = end.anchor.y;
                }
            }
        } else if (end.anchor.x - e0x as f64).abs() <= 0.55 {
            for p in &mut pts[t_lo..n] {
                p.x = end.anchor.x;
            }
        }
    } else {
        // Both ends share one straight axis (e.g. `belt_branch_proj_0` along y=8.2): keep end exact too.
        if end_horiz && (end.anchor.y - start.anchor.y).abs() < 1e-3 {
            for p in &mut pts {
                p.y = start.anchor.y;
            }
        } else if !end_horiz && (end.anchor.x - start.anchor.x).abs() < 1e-3 {
            for p in &mut pts {
                p.x = start.anchor.x;
            }
        }
    }

    let mut out: Vec<IsoCoord> = Vec::with_capacity(pts.len() + 6);
    out.push(IsoCoord::new(start.anchor.x, start.anchor.y, base_z));

    let first = pts[0];
    if start_horiz {
        if (first.y - start.anchor.y).abs() > 1e-4 {
            out.push(IsoCoord::new(first.x, start.anchor.y, base_z));
        }
    } else if (first.x - start.anchor.x).abs() > 1e-4 {
        out.push(IsoCoord::new(start.anchor.x, first.y, base_z));
    }

    out.extend(pts.iter().copied());

    let last = *pts.last().unwrap();
    if end_horiz {
        if (last.y - end.anchor.y).abs() > 1e-4 {
            out.push(IsoCoord::new(last.x, end.anchor.y, base_z));
        }
    } else if (last.x - end.anchor.x).abs() > 1e-4 {
        out.push(IsoCoord::new(end.anchor.x, last.y, base_z));
    }
    out.push(IsoCoord::new(end.anchor.x, end.anchor.y, base_z));
    out
}

/// Remove consecutive duplicate points and redundant collinear middle points (preserving 3D `z` ramps!).
pub fn simplify_surface_path(raw: Vec<IsoCoord>) -> Vec<IsoCoord> {
    let mut dedup: Vec<IsoCoord> = Vec::with_capacity(raw.len());
    for pt in raw {
        if let Some(last) = dedup.last()
            && (last.x - pt.x).abs() < 1e-4
            && (last.y - pt.y).abs() < 1e-4
            && (last.z - pt.z).abs() < 1e-4
        {
            continue;
        }
        dedup.push(pt);
    }
    if dedup.len() <= 2 {
        return dedup;
    }

    let mut out: Vec<IsoCoord> = Vec::with_capacity(dedup.len());
    out.push(dedup[0]);
    for i in 1..dedup.len() - 1 {
        let a = *out.last().unwrap();
        let b = dedup[i];
        let c = dedup[i + 1];
        let same_z = (a.z - b.z).abs() < 1e-4 && (b.z - c.z).abs() < 1e-4;
        let same_x = (a.x - b.x).abs() < 1e-4 && (b.x - c.x).abs() < 1e-4;
        let same_y = (a.y - b.y).abs() < 1e-4 && (b.y - c.y).abs() < 1e-4;
        if same_z && (same_x || same_y) {
            continue;
        }
        out.push(b);
    }
    out.push(*dedup.last().unwrap());
    out
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct AStarNode {
    f: u32,
    g: u32,
    state: u32,
}

impl Ord for AStarNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f
            .cmp(&self.f)
            .then_with(|| other.g.cmp(&self.g))
            .then_with(|| other.state.cmp(&self.state))
    }
}

impl PartialOrd for AStarNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_cleanly_around_blocking_obstacle_and_carries_items_along_surface() {
        let mut router = BeltRouter::new();
        // Drop a huge building right between start (0,0) and end (20,0)
        router.add_obstacle(ObstacleRect {
            id: "blocker".into(),
            x: 7.0,
            y: -4.0,
            w: 6.0,
            d: 8.0,
            pad: 0.6,
        });
        router.add_belt(BeltSpec {
            id: "b1".into(),
            node_id: "router_splitter".into(),
            route_key: "test".into(),
            shared_group: None,
            width: 1.5,
            palette: IsoPalette::Cyan,
            rail_style: BeltRailStyle::Dotted,
            chevron_style: BeltChevronStyle::Double,
            active_flow: true,
            label: Some("Q".into()),
            start: BeltTerminal {
                anchor: IsoCoord::new(0.0, 0.0, 0.0),
                dir: IsoDir::PosX,
                stub_len: 1.5,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(20.0, 0.0, 0.0),
                dir: IsoDir::NegX,
                stub_len: 1.5,
            },
            inspect: None,
        });

        let net = router.route_all();
        let b1 = net.by_id("b1").expect("belt routed");
        assert!(b1.bend_count >= 2, "must detour around blocking building");
        // Verify ZERO points along the sampled carry surface enter the obstacle box!
        for step in 0..=40 {
            let pt = BeltNetwork::sample_surface(&b1.carry_surface, step as f64);
            let inside = pt.x > 7.0 && pt.x < 13.0 && pt.y > -4.0 && pt.y < 4.0;
            assert!(!inside, "carry surface point {pt:?} clipped through obstacle!");
            assert!((pt.z - BELT_SURFACE_Z_OFFSET).abs() < 1e-4);
        }
    }

    #[test]
    fn shared_group_automatically_extends_spine_while_distinct_groups_stay_parallel() {
        let mut router = BeltRouter::new();
        // Two projects sharing `"project_manifold"`
        for (idx, py) in [(0, 0.0), (1, 14.0), (2, 28.0)] {
            router.add_belt(BeltSpec {
                id: format!("proj_{idx}"),
                node_id: "router_splitter".into(),
                route_key: format!("project:{idx}"),
                shared_group: Some("project_manifold".into()),
                width: 1.6,
                palette: IsoPalette::Purple,
                rail_style: BeltRailStyle::Solid,
                chevron_style: BeltChevronStyle::Single,
                active_flow: false,
                label: None,
                start: BeltTerminal {
                    anchor: IsoCoord::new(0.0, 0.0, 0.0),
                    dir: IsoDir::PosX,
                    stub_len: 2.0,
                },
                end: BeltTerminal {
                    anchor: IsoCoord::new(10.0, py, 0.0),
                    dir: IsoDir::NegX,
                    stub_len: 1.5,
                },
                inspect: None,
            });
        }
        let net = router.route_all();
        assert_eq!(net.belts.len(), 3);
        assert_eq!(net.by_id("proj_0").unwrap().crossings, 0);
        assert_eq!(net.by_id("proj_1").unwrap().crossings, 0);
        assert_eq!(net.by_id("proj_2").unwrap().crossings, 0);
    }

    #[test]
    fn forced_perpendicular_crossing_lifts_into_3d_overpass_bridge_and_carry_surface() {
        let mut router = BeltRouter::new();
        // Box both horizontal & vertical corridors between two tall walls so a 90° crossing is unavoidable.
        for (id, x, y) in [
            ("nw", -12.0, -12.0),
            ("ne", 3.0, -12.0),
            ("sw", -12.0, 3.0),
            ("se", 3.0, 3.0),
        ] {
            router.add_obstacle(ObstacleRect {
                id: id.into(),
                x,
                y,
                w: 9.0,
                d: 9.0,
                pad: 0.4,
            });
        }
        // Horizontal belt along y = 0 from x = -8 to x = 8
        router.add_belt(BeltSpec {
            id: "h_belt".into(),
            node_id: "router_splitter".into(),
            route_key: "h".into(),
            shared_group: None,
            width: 1.5,
            palette: IsoPalette::Cyan,
            rail_style: BeltRailStyle::Solid,
            chevron_style: BeltChevronStyle::Single,
            active_flow: true,
            label: None,
            start: BeltTerminal {
                anchor: IsoCoord::new(-8.0, 0.0, 0.0),
                dir: IsoDir::PosX,
                stub_len: 1.0,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(8.0, 0.0, 0.0),
                dir: IsoDir::NegX,
                stub_len: 1.0,
            },
            inspect: None,
        });
        // Vertical belt along x = 0 from y = -8 to y = 8 — must cross h_belt at (0, 0) via 3D bridge!
        router.add_belt(BeltSpec {
            id: "v_belt".into(),
            node_id: "router_splitter".into(),
            route_key: "v".into(),
            shared_group: None,
            width: 1.5,
            palette: IsoPalette::Yellow,
            rail_style: BeltRailStyle::Dashed,
            chevron_style: BeltChevronStyle::Bracketed,
            active_flow: true,
            label: None,
            start: BeltTerminal {
                anchor: IsoCoord::new(0.0, -8.0, 0.0),
                dir: IsoDir::PosY,
                stub_len: 1.0,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(0.0, 8.0, 0.0),
                dir: IsoDir::NegY,
                stub_len: 1.0,
            },
            inspect: None,
        });

        let net = router.route_all();
        let v = net.by_id("v_belt").expect("v_belt routed");
        assert_eq!(v.crossings, 1, "expected 1 perpendicular crossing bridge");
        assert!(
            v.waypoints.iter().any(|w| w.z >= BRIDGE_LIFT_Z - 1e-4),
            "crossing belt must lift to BRIDGE_LIFT_Z"
        );
        assert!(
            v.carry_surface
                .iter()
                .any(|w| w.z >= BRIDGE_LIFT_Z + BELT_SURFACE_Z_OFFSET - 1e-4),
            "items riding over a bridge must lift cleanly along carry_surface"
        );
    }
}
