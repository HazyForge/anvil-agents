#!/usr/bin/env python3
"""
Procedural 4-dir & 8-dir Isometric Sprite Atlas Generator for the Anvil Packet Courier Bot.

Inspired by Scenario's Iso Cycles methodology (2 authored diagonals + 2 mirrors ->
5 authored directions + 3 symmetric mirrors, locked palette, shared canvas & foot anchor,
clean binary alpha transparency, loop seam scoring, and pinned handoff -> idle return),
implemented 100% locally with Python + Pillow (zero external API calls, zero credits).

Outputs (under public/showcase/courier/):
  - anvil-courier-atlas-4dir.png   : Stage 1 proof sheet (4 diagonals: SE, NE authored + SW, NW mirrors)
  - anvil-courier-atlas.png        : Unified Stage 2 atlas (4 cycles x 8 dirs x 8 frames = 512x2048)
  - sheets/walk.png                : 8 dirs x 8 frames (carrying packet batch)
  - sheets/handoff.png             : 8 dirs x 8 frames (splitter handoff, returns to idle pose)
  - sheets/idle.png                : 8 dirs x 8 frames (ready idle loop)
  - sheets/patrol.png              : 8 dirs x 8 frames (unloaded walk loop)
  - anvil-courier-atlas.json       : Full metadata (palette, anchors, FPS, directions, seam QA metrics)
  - anvil-courier-contact-sheet.png: Annotated visual contact sheet for inspection
"""

from __future__ import annotations

import json
import math
import os
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Tuple

from PIL import Image, ImageDraw, ImageFont

# ---------------------------------------------------------------------------
# Shared Canvas, Anchor & Locked Anvil Iso Studio Palette (24 colors)
# ---------------------------------------------------------------------------

CELL_W = 64
CELL_H = 64
FOOT_ANCHOR_X = 32  # exact horizontal mirror center sits at 31.5 between px 31 and 32
FOOT_ANCHOR_Y = 54
FRAMES_PER_CYCLE = 8

# Locked 24-color palette harmonized directly with Anvil Iso Studio's PALETTES
PALETTE: Dict[str, Tuple[int, int, int]] = {
    # Outlines & Deep Graphite
    "ink":          (15, 23, 42),      # #0f172a - crisp pixel outline
    "graphite_dk":  (30, 41, 59),      # #1e293b - boots, recessed housing
    "graphite":     (51, 65, 85),      # #334155 - waist, dark trim, backpack
    "steel_dk":     (71, 85, 105),     # #475569 - legs, forks, side shadow
    "steel":        (100, 116, 139),   # #64748b - struts, arm links
    "slate_sh":     (148, 163, 184),   # #94a3b8 - chassis shaded face
    "slate":        (203, 213, 225),   # #cbd5e1 - chassis lit face
    "slate_hi":     (226, 232, 240),   # #e2e8f0 - top bevel
    "alabaster":    (248, 250, 252),   # #f8fafc - top hood highlight
    # Anvil Industrial Orange / Amber (joints, stripe, batch packet #1)
    "orange_dk":    (154, 52, 18),     # #9a3412
    "orange":       (234, 88, 12),     # #ea580c
    "orange_lt":    (251, 146, 60),    # #fb923c
    "amber_hi":     (254, 215, 170),   # #fed7aa
    "gold_spark":   (251, 191, 36),    # #fbbf24
    # Anvil Cobalt / Cyan Visor & Telemetry (packet #2, optic bar, spark)
    "cobalt_dk":    (30, 64, 175),     # #1e40af
    "cobalt":       (37, 99, 235),     # #2563eb
    "blue_lt":      (96, 165, 250),    # #60a5fa
    "blue_hi":      (191, 219, 254),   # #bfdbfe
    "cyan":         (34, 211, 238),    # #22d3ee
    "cyan_hi":      (165, 243, 252),   # #a5f3fc
    # Anvil Green Status / Active Model Signal
    "green_dk":     (21, 128, 61),     # #15803d
    "green":        (74, 222, 128),    # #4ade80
    # Unsure / Categorizer Purple (batch packet #3)
    "purple_dk":    (126, 34, 206),    # #7e22ce
    "purple_lt":    (192, 132, 252),   # #c084fc
}

PALETTE_RGB_SET = set(PALETTE.values())

def rgb_to_hex(c: Tuple[int, int, int]) -> str:
    return f"#{c[0]:02x}{c[1]:02x}{c[2]:02x}"


# ---------------------------------------------------------------------------
# Direction definitions matching Anvil Iso Studio's projection:
#   worldX = (x - y) * 10.4
#   worldY = (x + y) * 6.0 - z * 12.0
# Yaw angle in iso world XY plane (degrees, 0 = +X = SE, 90 = +Y = SW, etc.)
# ---------------------------------------------------------------------------

DIRECTIONS_8 = [
    {"id": "S",  "source": "authored", "mirrorOf": None, "yawDeg": 45.0,   "iso": [ 1,  1], "screen": [ 0.0,    1.0],   "in4Dir": False, "symmetric": True},
    {"id": "SE", "source": "authored", "mirrorOf": None, "yawDeg": 0.0,    "iso": [ 1,  0], "screen": [ 0.866,  0.5],   "in4Dir": True,  "symmetric": False},
    {"id": "E",  "source": "authored", "mirrorOf": None, "yawDeg": -45.0,  "iso": [ 1, -1], "screen": [ 1.0,    0.0],   "in4Dir": False, "symmetric": False},
    {"id": "NE", "source": "authored", "mirrorOf": None, "yawDeg": -90.0,  "iso": [ 0, -1], "screen": [ 0.866, -0.5],   "in4Dir": True,  "symmetric": False},
    {"id": "N",  "source": "authored", "mirrorOf": None, "yawDeg": -135.0, "iso": [-1, -1], "screen": [ 0.0,   -1.0],   "in4Dir": False, "symmetric": True},
    {"id": "NW", "source": "mirrored", "mirrorOf": "NE", "yawDeg": 180.0,  "iso": [-1,  0], "screen": [-0.866, -0.5],   "in4Dir": True,  "symmetric": False},
    {"id": "W",  "source": "mirrored", "mirrorOf": "E",  "yawDeg": 135.0,  "iso": [-1,  1], "screen": [-1.0,    0.0],   "in4Dir": False, "symmetric": False},
    {"id": "SW", "source": "mirrored", "mirrorOf": "SE", "yawDeg": 90.0,   "iso": [ 0,  1], "screen": [-0.866,  0.5],   "in4Dir": True,  "symmetric": False},
]

DIRECTIONS_4 = [d for d in DIRECTIONS_8 if d["in4Dir"]]

# Cycle specifications including per-direction FPS tuning (foreshortened S/N walk slightly brisker,
# inspired by Scenario Iso Cycles Step 8).
CYCLES = [
    {
        "id": "walk",
        "label": "Walk (Batch)",
        "loop": True,
        "returnTo": None,
        "baseFps": 10.0,
        "fpsByDirection": {"S": 11.5, "SE": 10.0, "E": 10.0, "NE": 10.0, "N": 11.5, "NW": 10.0, "W": 10.0, "SW": 10.0},
        "description": "Walks in carrying a 3-packet Anvil batch stack",
    },
    {
        "id": "handoff",
        "label": "Splitter Handoff",
        "loop": False,
        "returnTo": "idle",
        "baseFps": 10.0,
        "fpsByDirection": {"S": 10.0, "SE": 10.0, "E": 10.0, "NE": 10.0, "N": 10.0, "NW": 10.0, "W": 10.0, "SW": 10.0},
        "description": "Extends lifter tray, releases batch into splitter with confirm flash, returns to idle rest pose",
    },
    {
        "id": "idle",
        "label": "Ready Idle",
        "loop": True,
        "returnTo": None,
        "baseFps": 6.0,
        "fpsByDirection": {"S": 6.0, "SE": 6.0, "E": 6.0, "NE": 6.0, "N": 6.0, "NW": 6.0, "W": 6.0, "SW": 6.0},
        "description": "Grounded ready stance beside splitter with gentle breathing bob and visor telemetry scan",
    },
    {
        "id": "patrol",
        "label": "Walk (Empty)",
        "loop": True,
        "returnTo": None,
        "baseFps": 10.5,
        "fpsByDirection": {"S": 12.0, "SE": 10.5, "E": 10.5, "NE": 10.5, "N": 12.0, "NW": 10.5, "W": 10.5, "SW": 10.5},
        "description": "Unloaded bipedal walk cycle with natural counter-swinging arms after handoff",
    },
]

# ---------------------------------------------------------------------------
# Lightweight 3D Isometric Voxel/OBB Software Z-Buffer Renderer
# ---------------------------------------------------------------------------

# Scale in pixels per bot local unit (compact ~38-42 px tall courier inside 64x64 cell with generous margin)
UNIT_PX = 9.8
# Iso projection axes matching Anvil Iso Studio (10.4 / 6.0 = 1.7333 -> true 30 deg!)
ISO_X_DX = 0.8660254 * UNIT_PX
ISO_X_DY = 0.5000000 * UNIT_PX
ISO_Y_DX = -0.8660254 * UNIT_PX
ISO_Y_DY = 0.5000000 * UNIT_PX
ISO_Z_DY = -1.0000000 * UNIT_PX

# Center of horizontal flip for 64px canvas is 31.5; place 3D ground origin at 51.0 so boot soles land cleanly on FOOT_ANCHOR_Y=54
ORIGIN_PX = 31.5
ORIGIN_PY = 51.0


@dataclass
class BoxPart:
    """Oriented 3D box in bot-local space:
    +x = forward (bot facing direction)
    +y = bot's right side
    +z = up (0 = ground plane / soles of boots)
    """
    part_id: int
    cx: float
    cy: float
    cz: float
    hx: float
    hy: float
    hz: float
    # Palette color names for (top +z, bottom -z, front +x, back -x, right +y, left -y)
    col_top: str
    col_front: str
    col_back: str
    col_right: str
    col_left: str
    col_bottom: str = "graphite_dk"
    pitch_deg: float = 0.0   # rotation around local Y (+pitch tilts +x downward / forward lean)
    roll_deg: float = 0.0    # rotation around local X
    yaw_offset_deg: float = 0.0
    is_emissive: bool = False
    is_spark: bool = False   # if True, skips heavy dark outline so sparks stay bright & crisp


class ZBuffer:
    def __init__(self, w: int, h: int):
        self.w = w
        self.h = h
        self.depth = [-1e9] * (w * h)
        self.color: List[Optional[Tuple[int, int, int]]] = [None] * (w * h)
        self.part_id = [0] * (w * h)
        self.no_outline = [False] * (w * h)

    def plot(self, x: int, y: int, d: float, col: Tuple[int, int, int], pid: int, no_outline: bool = False):
        if 0 <= x < self.w and 0 <= y < self.h:
            idx = y * self.w + x
            if d > self.depth[idx]:
                self.depth[idx] = d
                self.color[idx] = col
                self.part_id[idx] = pid
                self.no_outline[idx] = no_outline


def rot_local(x: float, y: float, z: float, pitch_deg: float, roll_deg: float, yaw_deg: float) -> Tuple[float, float, float]:
    # Roll around X
    if roll_deg != 0.0:
        r = math.radians(roll_deg)
        cr, sr = math.cos(r), math.sin(r)
        y, z = y * cr - z * sr, y * sr + z * cr
    # Pitch around Y (+pitch tips +x down towards -z, +z forward towards +x)
    if pitch_deg != 0.0:
        p = math.radians(pitch_deg)
        cp, sp = math.cos(p), math.sin(p)
        x, z = x * cp + z * sp, -x * sp + z * cp
    # Yaw around Z
    if yaw_deg != 0.0:
        a = math.radians(yaw_deg)
        ca, sa = math.cos(a), math.sin(a)
        x, y = x * ca - y * sa, x * sa + y * ca
    return x, y, z


def local_to_iso_world(lx: float, ly: float, lz: float, bot_yaw_deg: float) -> Tuple[float, float, float]:
    a = math.radians(bot_yaw_deg)
    ca, sa = math.cos(a), math.sin(a)
    wx = lx * ca - ly * sa
    wy = lx * sa + ly * ca
    return wx, wy, lz


def project_iso(wx: float, wy: float, wz: float) -> Tuple[float, float, float]:
    sx = ORIGIN_PX + wx * ISO_X_DX + wy * ISO_Y_DX
    sy = ORIGIN_PY + wx * ISO_X_DY + wy * ISO_Y_DY + wz * ISO_Z_DY
    # Camera looks from (+inf, +inf, +inf) toward origin in Anvil iso coordinates:
    # larger (wx + wy) is closer to camera; larger wz is higher/closer to top-down camera.
    depth = (wx + wy) * 0.70710678 + wz * 0.57735027
    return sx, sy, depth


def rasterize_quad(
    zb: ZBuffer,
    pts: List[Tuple[float, float, float]],
    col: Tuple[int, int, int],
    pid: int,
    no_outline: bool = False,
):
    # Backface cull in 2D screen space (CCW winding in screen coords -> visible when cross > 0 or < 0;
    # we supply outward-facing CCW quads and check signed area).
    x0, y0, z0 = pts[0]
    x1, y1, z1 = pts[1]
    x2, y2, z2 = pts[2]
    x3, y3, z3 = pts[3]

    # Split quad into two triangles (0,1,2) and (0,2,3)
    for (ax, ay, az), (bx, by, bz), (cx, cy, cz) in [
        ((x0, y0, z0), (x1, y1, z1), (x2, y2, z2)),
        ((x0, y0, z0), (x2, y2, z2), (x3, y3, z3)),
    ]:
        area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
        if abs(area) < 1e-6:
            continue
        min_x = max(0, int(math.floor(min(ax, bx, cx))))
        max_x = min(zb.w - 1, int(math.ceil(max(ax, bx, cx))))
        min_y = max(0, int(math.floor(min(ay, by, cy))))
        max_y = min(zb.h - 1, int(math.ceil(max(ay, by, cy))))
        inv_area = 1.0 / area
        for py in range(min_y, max_y + 1):
            sy = py + 0.5
            for px in range(min_x, max_x + 1):
                sx = px + 0.5
                w0 = ((bx - sx) * (cy - sy) - (by - sy) * (cx - sx)) * inv_area
                w1 = ((cx - sx) * (ay - sy) - (cy - sy) * (ax - sx)) * inv_area
                w2 = 1.0 - w0 - w1
                if w0 >= -1e-4 and w1 >= -1e-4 and w2 >= -1e-4:
                    d = w0 * az + w1 * bz + w2 * cz
                    zb.plot(px, py, d, col, pid, no_outline)


def render_box(zb: ZBuffer, part: BoxPart, bot_yaw_deg: float, symmetric_lighting: bool):
    hx, hy, hz = part.hx, part.hy, part.hz
    # 8 corners in box-local space
    corners_local = [
        (-hx, -hy, -hz),  # 0
        ( hx, -hy, -hz),  # 1
        ( hx,  hy, -hz),  # 2
        (-hx,  hy, -hz),  # 3
        (-hx, -hy,  hz),  # 4
        ( hx, -hy,  hz),  # 5
        ( hx,  hy,  hz),  # 6
        (-hx,  hy,  hz),  # 7
    ]
    proj = []
    world_corners = []
    for vx, vy, vz in corners_local:
        rx, ry, rz = rot_local(vx, vy, vz, part.pitch_deg, part.roll_deg, part.yaw_offset_deg)
        wx, wy, wz = local_to_iso_world(part.cx + rx, part.cy + ry, part.cz + rz, bot_yaw_deg)
        world_corners.append((wx, wy, wz))
        proj.append(project_iso(wx, wy, wz))

    # View vector from origin toward isometric camera: normalized (1, 1, 1.15)
    vx_cam, vy_cam, vz_cam = 0.54, 0.54, 0.64

    faces = [
        ((4, 5, 6, 7), ( 0,  0,  1), part.col_top),     # top (+z)
        ((0, 3, 2, 1), ( 0,  0, -1), part.col_bottom),  # bottom (-z)
        ((1, 2, 6, 5), ( 1,  0,  0), part.col_front),   # front (+x)
        ((3, 0, 4, 7), (-1,  0,  0), part.col_back),    # back (-x)
        ((2, 3, 7, 6), ( 0,  1,  0), part.col_right),   # right (+y)
        ((0, 1, 5, 4), ( 0, -1,  0), part.col_left),    # left (-y)
    ]

    for idx_tuple, (nx, ny, nz), col_name in faces:
        # Rotate face normal into world space
        rnx, rny, rnz = rot_local(nx, ny, nz, part.pitch_deg, part.roll_deg, part.yaw_offset_deg)
        wnx, wny, wnz = local_to_iso_world(rnx, rny, rnz, bot_yaw_deg)
        ndotv = wnx * vx_cam + wny * vy_cam + wnz * vz_cam
        if ndotv <= 0.02:
            continue  # facing away from camera
        # For strictly symmetric views (S & N), keep left/right chassis faces equally lit so silhouette & shading match!
        resolved_col_name = col_name
        if symmetric_lighting and not part.is_emissive and col_name == part.col_right and part.col_right != part.col_left:
            # Blend side face choices symmetrically: pick mid tone on both sides of S/N
            resolved_col_name = part.col_left
        col = PALETTE[resolved_col_name]
        quad = [proj[i] for i in idx_tuple]
        rasterize_quad(zb, quad, col, part.part_id, part.is_spark)


# ---------------------------------------------------------------------------
# Anvil Packet Courier Bot Rig & Cycle Kinematics
# ---------------------------------------------------------------------------

def build_courier_parts(cycle_id: str, frame_idx: int) -> List[BoxPart]:
    """Build articulated 3D parts for Anvil Packet Courier Bot at `(cycle_id, frame_idx)`."""
    t = frame_idx / float(FRAMES_PER_CYCLE)  # 0..0.875
    phase = 2.0 * math.pi * t

    # Default neutral / idle rest pose parameters
    bob_z = 0.0
    torso_pitch = 0.0
    torso_yaw = 0.0
    left_leg_swing = 0.0
    right_leg_swing = 0.0
    left_foot_lift = 0.0
    right_foot_lift = 0.0

    # Arms (local offset from shoulder mount + pitch)
    arm_extend_x = 0.0
    arm_lift_z = 0.0
    arm_l_swing = 0.0
    arm_r_swing = 0.0
    arm_pitch = 0.0
    arms_carrying = False

    # Batch crate visibility & offset
    show_batch = False
    batch_dx = 0.0
    batch_dz = 0.0
    batch_pitch = 0.0
    batch_scale = 1.0

    # Visor & Beacon signals
    visor_color = "cyan"
    visor_glint_y = 0.0  # lateral scan position along visor (-0.42..+0.42)
    beacon_color = "cyan"
    show_spark = False
    spark_phase = 0.0

    if cycle_id == "walk":
        # Carrying a 3-packet Anvil batch stack!
        # Cosine-anchored stride starts at contact turnaround so f7 -> f0 seam is smaller than mid-swing motion.
        arms_carrying = True
        show_batch = True
        beacon_color = "gold_spark" if (frame_idx % 4 in (1, 2)) else "amber_hi"
        stride = math.cos(phase)
        swing_vel = math.sin(phase)
        left_leg_swing = 0.42 * stride
        right_leg_swing = -0.42 * stride
        left_foot_lift = 0.24 * max(0.0, -swing_vel)
        right_foot_lift = 0.24 * max(0.0, swing_vel)
        # Double-frequency stride bob (lowest at contact f0/f4, highest at passing f2/f6)
        bob_z = 0.14 * (1.0 - math.cos(2.0 * phase)) * 0.5
        torso_pitch = 4.5 + 2.2 * (1.0 - math.cos(2.0 * phase)) * 0.5
        torso_yaw = 3.2 * stride
        arm_extend_x = 0.30
        arm_lift_z = 0.04 + 0.06 * (1.0 - math.cos(2.0 * phase)) * 0.5
        arm_pitch = -5.0
        batch_dx = 0.0
        batch_dz = 0.05 * (1.0 - math.cos(2.0 * phase)) * 0.5
        visor_glint_y = 0.16 * stride

    elif cycle_id == "patrol":
        # Unloaded brisk walk cycle with natural arm counter-swing (cosine-anchored turnaround seam)
        arms_carrying = False
        show_batch = False
        beacon_color = "cyan" if (frame_idx % 4 in (0, 3)) else "cyan_hi"
        stride = math.cos(phase)
        swing_vel = math.sin(phase)
        left_leg_swing = 0.45 * stride
        right_leg_swing = -0.45 * stride
        left_foot_lift = 0.25 * max(0.0, -swing_vel)
        right_foot_lift = 0.25 * max(0.0, swing_vel)
        bob_z = 0.14 * (1.0 - math.cos(2.0 * phase)) * 0.5
        torso_pitch = 3.5 + 2.0 * (1.0 - math.cos(2.0 * phase)) * 0.5
        torso_yaw = 4.8 * stride
        arm_l_swing = -0.28 * stride
        arm_r_swing = 0.28 * stride
        visor_glint_y = 0.20 * stride

    elif cycle_id == "idle":
        # Calm ready stance beside splitter, looping smoothly.
        # Cosine-anchored breath: f=0 is exact neutral rest (0.0, zero velocity) matching handoff[7]!
        arms_carrying = False
        show_batch = False
        breath = 0.5 * (1.0 - math.cos(phase))  # 0 at f0, peaks 1 at f4, returns gently at f7 -> f0
        bob_z = 0.11 * breath
        torso_pitch = 1.6 * breath
        arm_lift_z = 0.05 * breath
        # Smooth lateral visor scan starting centered at f0 with gentle wrap
        visor_glint_y = 0.30 * math.sin(phase) * (0.35 + 0.65 * breath)
        beacon_color = "cyan_hi" if frame_idx in (3, 4, 5) else "cyan"

    elif cycle_id == "handoff":
        # 8-frame Splitter Handoff sequence — Frame 7 lands EXACTLY on Idle Frame 0 rest pose!
        # f0: arrives holding batch steady
        # f1: leans forward, extends lifter tray toward splitter
        # f2: max reach, tray tilts down, batch slides forward
        # f3: batch transfers with cyan/gold spark + green confirm visor/beacon
        # f4: batch drops into intake, happy mini-recoil + green glow
        # f5: empty arms retract halfway
        # f6: torso straightens, arms almost home
        # f7: exact Idle Frame 0 rest pose!
        if frame_idx == 0:
            arms_carrying = True
            show_batch = True
            bob_z = 0.02
            torso_pitch = 4.0
            arm_extend_x = 0.32
            arm_lift_z = 0.06
            beacon_color = "gold_spark"
        elif frame_idx == 1:
            arms_carrying = True
            show_batch = True
            bob_z = -0.04
            torso_pitch = 9.0
            left_leg_swing = 0.10
            right_leg_swing = -0.10
            arm_extend_x = 0.58
            arm_lift_z = 0.16
            arm_pitch = 6.0
            batch_dx = 0.05
            batch_dz = 0.03
            beacon_color = "gold_spark"
        elif frame_idx == 2:
            arms_carrying = True
            show_batch = True
            bob_z = -0.06
            torso_pitch = 13.0
            left_leg_swing = 0.14
            right_leg_swing = -0.14
            arm_extend_x = 0.72
            arm_lift_z = 0.05
            arm_pitch = 18.0
            batch_dx = 0.26
            batch_dz = -0.06
            batch_pitch = 14.0
            beacon_color = "amber_hi"
        elif frame_idx == 3:
            arms_carrying = True
            show_batch = True
            bob_z = 0.03
            torso_pitch = 10.0
            left_leg_swing = 0.12
            right_leg_swing = -0.12
            arm_extend_x = 0.68
            arm_lift_z = 0.08
            arm_pitch = 12.0
            batch_dx = 0.54
            batch_dz = -0.22
            batch_pitch = 10.0
            batch_scale = 0.85
            show_spark = True
            spark_phase = 0.0
            visor_color = "green"
            beacon_color = "green"
        elif frame_idx == 4:
            arms_carrying = True
            show_batch = True
            bob_z = 0.10
            torso_pitch = 3.0
            left_leg_swing = 0.06
            right_leg_swing = -0.06
            arm_extend_x = 0.50
            arm_lift_z = 0.14
            arm_pitch = -4.0
            batch_dx = 0.74
            batch_dz = -0.40
            batch_scale = 0.58
            show_spark = True
            spark_phase = 1.0
            visor_color = "green"
            beacon_color = "green"
        elif frame_idx == 5:
            arms_carrying = False
            show_batch = False
            bob_z = 0.06
            torso_pitch = 1.0
            arm_extend_x = 0.24
            arm_lift_z = 0.08
            visor_color = "cyan_hi"
            beacon_color = "green"
        elif frame_idx == 6:
            arms_carrying = False
            show_batch = False
            bob_z = 0.02
            torso_pitch = 0.3
            arm_extend_x = 0.08
            arm_lift_z = 0.03
            visor_color = "cyan"
            beacon_color = "cyan_hi"
        else:  # frame_idx == 7 -> EXACT idle[0] rest pose!
            arms_carrying = False
            show_batch = False
            bob_z = 0.0
            torso_pitch = 0.0
            arm_extend_x = 0.0
            arm_lift_z = 0.0
            visor_color = "cyan"
            beacon_color = "cyan"

    parts: List[BoxPart] = []

    # ------------------------------------------------------------------
    # 1. Legs & Boots (grounded strictly at z = 0 when stance foot plants!)
    # ------------------------------------------------------------------
    # Left leg (y = -0.44) & Right leg (y = +0.44)
    for side, swing, lift, pid_base in [
        (-1.0, left_leg_swing, left_foot_lift, 10),
        ( 1.0, right_leg_swing, right_foot_lift, 20),
    ]:
        ly = side * 0.42
        # Rubberized Industrial Boot (sole at z = lift)
        parts.append(BoxPart(
            part_id=pid_base + 1,
            cx=swing + 0.06,
            cy=ly,
            cz=lift + 0.18,
            hx=0.32, hy=0.22, hz=0.18,
            col_top="steel_dk", col_front="graphite", col_back="graphite_dk",
            col_right="graphite_dk", col_left="graphite", col_bottom="graphite_dk",
        ))
        # Orange Ankle Servo Joint
        parts.append(BoxPart(
            part_id=pid_base + 2,
            cx=swing * 0.85,
            cy=ly,
            cz=lift + 0.42,
            hx=0.17, hy=0.19, hz=0.12,
            col_top="orange_lt", col_front="orange", col_back="orange_dk",
            col_right="orange_dk", col_left="orange", col_bottom="orange_dk",
        ))
        # Shin / Leg Strut connecting ankle to pelvis
        hip_z = 1.08 + bob_z
        ankle_z = lift + 0.50
        mid_z = 0.5 * (hip_z + ankle_z)
        half_h = max(0.18, 0.5 * (hip_z - ankle_z) + 0.08)
        mid_x = swing * 0.45
        leg_pitch = -math.degrees(math.atan2(swing * 0.85, max(0.35, hip_z - ankle_z))) * 0.6
        parts.append(BoxPart(
            part_id=pid_base + 3,
            cx=mid_x,
            cy=ly,
            cz=mid_z,
            hx=0.17, hy=0.17, hz=half_h,
            col_top="slate", col_front="steel", col_back="steel_dk",
            col_right="steel_dk", col_left="steel", col_bottom="graphite",
            pitch_deg=leg_pitch,
        ))

    # ------------------------------------------------------------------
    # 2. Pelvis / Waist Collar
    # ------------------------------------------------------------------
    waist_z = 1.18 + bob_z
    parts.append(BoxPart(
        part_id=30,
        cx=0.0, cy=0.0, cz=waist_z,
        hx=0.46, hy=0.58, hz=0.17,
        col_top="steel", col_front="graphite", col_back="graphite_dk",
        col_right="graphite_dk", col_left="graphite",
        yaw_offset_deg=torso_yaw * 0.4,
    ))

    # Helper to transform chassis-attached offsets with torso pitch & yaw
    torso_pivot_z = 1.32 + bob_z

    def on_torso(ox: float, oy: float, oz: float) -> Tuple[float, float, float]:
        rx, ry, rz = rot_local(ox, oy, oz, torso_pitch, 0.0, torso_yaw)
        return rx, ry, torso_pivot_z + rz

    # ------------------------------------------------------------------
    # 3. Main Anvil Chassis Housing
    # ------------------------------------------------------------------
    tx, ty, tz = on_torso(0.0, 0.0, 0.72)
    parts.append(BoxPart(
        part_id=40,
        cx=tx, cy=ty, cz=tz,
        hx=0.66, hy=0.78, hz=0.68,
        col_top="alabaster",
        col_front="slate",
        col_back="slate_sh",
        col_right="slate_sh",
        col_left="slate",
        col_bottom="steel_dk",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
    ))

    # Top Chamfered Hood Cap + Signature Anvil Orange Center Stripe
    hx_c, hy_c, hz_c = on_torso(0.0, 0.0, 1.46)
    parts.append(BoxPart(
        part_id=41,
        cx=hx_c, cy=hy_c, cz=hz_c,
        hx=0.54, hy=0.64, hz=0.12,
        col_top="alabaster",
        col_front="slate_hi",
        col_back="slate",
        col_right="slate",
        col_left="slate_hi",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
    ))
    sx_c, sy_c, sz_c = on_torso(0.04, 0.0, 1.56)
    parts.append(BoxPart(
        part_id=42,
        cx=sx_c, cy=sy_c, cz=sz_c,
        hx=0.46, hy=0.20, hz=0.06,
        col_top="orange_lt",
        col_front="orange",
        col_back="orange_dk",
        col_right="orange_dk",
        col_left="orange",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
        is_emissive=True,
    ))

    # Front Visor Bezel (deep graphite frame + cobalt screen + glowing cyan optic bar)
    vx, vy, vz = on_torso(0.64, 0.0, 0.90)
    parts.append(BoxPart(
        part_id=43,
        cx=vx, cy=vy, cz=vz,
        hx=0.10, hy=0.62, hz=0.32,
        col_top="graphite",
        col_front="cobalt_dk",
        col_back="graphite_dk",
        col_right="graphite_dk",
        col_left="graphite",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
        is_emissive=True,
    ))
    # Inner glowing cyan visor strip
    gx, gy, gz = on_torso(0.71, 0.0, 0.90)
    parts.append(BoxPart(
        part_id=44,
        cx=gx, cy=gy, cz=gz,
        hx=0.06, hy=0.50, hz=0.14,
        col_top=visor_color,
        col_front=visor_color,
        col_back=visor_color,
        col_right=visor_color,
        col_left=visor_color,
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
        is_emissive=True,
    ))
    # Animated specular eye/scan glint moving along visor
    ex, ey, ez = on_torso(0.74, visor_glint_y, 0.92)
    parts.append(BoxPart(
        part_id=45,
        cx=ex, cy=ey, cz=ez,
        hx=0.05, hy=0.12, hz=0.09,
        col_top="cyan_hi", col_front="cyan_hi", col_back="cyan_hi",
        col_right="cyan_hi", col_left="cyan_hi",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
        is_emissive=True,
    ))

    # Lower Front Bumper / Intake Trim
    bx, by, bz = on_torso(0.66, 0.0, 0.30)
    parts.append(BoxPart(
        part_id=46,
        cx=bx, cy=by, cz=bz,
        hx=0.08, hy=0.56, hz=0.16,
        col_top="steel", col_front="graphite", col_back="graphite_dk",
        col_right="graphite_dk", col_left="graphite",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
    ))

    # Rear Battery / Telemetry Pack (gives N, NE, NW unmistakable rear silhouette!)
    rx_b, ry_b, rz_b = on_torso(-0.74, 0.0, 0.72)
    parts.append(BoxPart(
        part_id=47,
        cx=rx_b, cy=ry_b, cz=rz_b,
        hx=0.20, hy=0.52, hz=0.48,
        col_top="steel",
        col_front="graphite",
        col_back="graphite",
        col_right="graphite_dk",
        col_left="steel_dk",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
    ))
    # Rear Green Charge Gauge Strip (visible on N, NE, NW!)
    cgx, cgy, cgz = on_torso(-0.92, 0.0, 0.76)
    parts.append(BoxPart(
        part_id=48,
        cx=cgx, cy=cgy, cz=cgz,
        hx=0.06, hy=0.22, hz=0.30,
        col_top="green", col_front="green_dk", col_back="green",
        col_right="green_dk", col_left="green_dk",
        pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
        is_emissive=True,
    ))
    # Rear Twin Orange Exhaust Vents (symmetric left/right!)
    for side_v, pid_v in [(-1.0, 49), (1.0, 50)]:
        evx, evy, evz = on_torso(-0.88, side_v * 0.36, 0.42)
        parts.append(BoxPart(
            part_id=pid_v,
            cx=evx, cy=evy, cz=evz,
            hx=0.08, hy=0.10, hz=0.12,
            col_top="orange_lt", col_front="orange_dk", col_back="orange",
            col_right="orange_dk", col_left="orange",
            pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
            is_emissive=True,
        ))

    # Top Telemetry Antenna Mast + Glowing Beacon Orb
    ax, ay, az = on_torso(-0.18, 0.0, 1.84)
    parts.append(BoxPart(
        part_id=51,
        cx=ax, cy=ay, cz=az,
        hx=0.06, hy=0.06, hz=0.28,
        col_top="steel", col_front="graphite", col_back="graphite_dk",
        col_right="graphite_dk", col_left="graphite",
        pitch_deg=torso_pitch * 0.6, yaw_offset_deg=torso_yaw,
    ))
    bex, bey, bez = on_torso(-0.18, 0.0, 2.18)
    parts.append(BoxPart(
        part_id=52,
        cx=bex, cy=bey, cz=bez,
        hx=0.14, hy=0.14, hz=0.14,
        col_top=beacon_color, col_front=beacon_color, col_back=beacon_color,
        col_right=beacon_color, col_left=beacon_color,
        pitch_deg=torso_pitch * 0.6, yaw_offset_deg=torso_yaw,
        is_emissive=True,
    ))

    # ------------------------------------------------------------------
    # 4. Articulated Twin Lifter Arms & Shoulders
    # ------------------------------------------------------------------
    for side, swing_arm, pid_a in [(-1.0, arm_l_swing, 60), (1.0, arm_r_swing, 70)]:
        # Orange Shoulder Pivot Ring
        shx, shy, shz = on_torso(0.08, side * 0.88, 0.72)
        parts.append(BoxPart(
            part_id=pid_a,
            cx=shx, cy=shy, cz=shz,
            hx=0.22, hy=0.16, hz=0.22,
            col_top="orange_lt", col_front="orange", col_back="orange_dk",
            col_right="orange_dk", col_left="orange",
            pitch_deg=torso_pitch, yaw_offset_deg=torso_yaw,
            is_emissive=True,
        ))

        if arms_carrying:
            # Extended forward lifter arms holding the batch tray
            fx_off = 0.56 + arm_extend_x
            fz_off = 0.48 + arm_lift_z
            ax2, ay2, az2 = on_torso(fx_off, side * 0.86, fz_off)
            parts.append(BoxPart(
                part_id=pid_a + 1,
                cx=ax2, cy=ay2, cz=az2,
                hx=0.46 + arm_extend_x * 0.35, hy=0.13, hz=0.14,
                col_top="slate", col_front="steel", col_back="steel_dk",
                col_right="steel_dk", col_left="steel",
                pitch_deg=torso_pitch + arm_pitch, yaw_offset_deg=torso_yaw,
            ))
            # Forklip / hand clamp pad at tip
            hx2, hy2, hz2 = on_torso(fx_off + 0.44 + arm_extend_x * 0.2, side * 0.70, fz_off - 0.04)
            parts.append(BoxPart(
                part_id=pid_a + 2,
                cx=hx2, cy=hy2, cz=hz2,
                hx=0.16, hy=0.20, hz=0.14,
                col_top="steel", col_front="graphite", col_back="graphite_dk",
                col_right="graphite_dk", col_left="graphite",
                pitch_deg=torso_pitch + arm_pitch, yaw_offset_deg=torso_yaw,
            ))
        else:
            # Neutral / patrol swinging arms neatly alongside chassis
            ax2, ay2, az2 = on_torso(0.16 + arm_extend_x + swing_arm, side * 0.90, 0.34 + arm_lift_z)
            parts.append(BoxPart(
                part_id=pid_a + 1,
                cx=ax2, cy=ay2, cz=az2,
                hx=0.16, hy=0.14, hz=0.38,
                col_top="slate", col_front="steel", col_back="steel_dk",
                col_right="steel_dk", col_left="steel",
                pitch_deg=torso_pitch - swing_arm * 42.0, yaw_offset_deg=torso_yaw,
            ))
            # Compact claw tip
            hx2, hy2, hz2 = on_torso(0.24 + arm_extend_x + swing_arm * 1.25, side * 0.88, 0.02 + arm_lift_z)
            parts.append(BoxPart(
                part_id=pid_a + 2,
                cx=hx2, cy=hy2, cz=hz2,
                hx=0.18, hy=0.14, hz=0.13,
                col_top="steel", col_front="graphite", col_back="graphite_dk",
                col_right="graphite_dk", col_left="graphite",
                pitch_deg=torso_pitch - swing_arm * 42.0, yaw_offset_deg=torso_yaw,
            ))

    # ------------------------------------------------------------------
    # 5. Anvil Packet Batch Stack (3 typed clause parcels carried on tray)
    # ------------------------------------------------------------------
    if show_batch:
        base_x = 1.00 + arm_extend_x + batch_dx
        base_z = 0.42 + arm_lift_z + batch_dz
        s = batch_scale

        # Metal carrier tray plate under the batch
        if batch_scale > 0.75:
            trx, try_, trz = on_torso(0.98 + arm_extend_x, 0.0, 0.28 + arm_lift_z)
            parts.append(BoxPart(
                part_id=80,
                cx=trx, cy=try_, cz=trz,
                hx=0.36, hy=0.66, hz=0.07,
                col_top="steel", col_front="graphite", col_back="graphite_dk",
                col_right="graphite_dk", col_left="graphite",
                pitch_deg=torso_pitch + arm_pitch, yaw_offset_deg=torso_yaw,
            ))

        # Bottom Parcel: Orange (Project / Burst Packet)
        p1x, p1y, p1z = on_torso(base_x, 0.0, base_z + 0.14 * s)
        parts.append(BoxPart(
            part_id=81,
            cx=p1x, cy=p1y, cz=p1z,
            hx=0.34 * s, hy=0.52 * s, hz=0.16 * s,
            col_top="amber_hi", col_front="orange_lt", col_back="orange_dk",
            col_right="orange", col_left="orange_lt", col_bottom="orange_dk",
            pitch_deg=torso_pitch + batch_pitch, yaw_offset_deg=torso_yaw,
        ))
        # Middle Parcel: Cobalt Blue (General Q Packet)
        p2x, p2y, p2z = on_torso(base_x - 0.02 * s, 0.0, base_z + 0.44 * s)
        parts.append(BoxPart(
            part_id=82,
            cx=p2x, cy=p2y, cz=p2z,
            hx=0.30 * s, hy=0.46 * s, hz=0.15 * s,
            col_top="blue_hi", col_front="blue_lt", col_back="cobalt_dk",
            col_right="cobalt", col_left="blue_lt", col_bottom="cobalt_dk",
            pitch_deg=torso_pitch + batch_pitch, yaw_offset_deg=torso_yaw,
        ))
        # Top Parcel: Purple (Lookback / ? Packet)
        p3x, p3y, p3z = on_torso(base_x - 0.03 * s, 0.0, base_z + 0.72 * s)
        parts.append(BoxPart(
            part_id=83,
            cx=p3x, cy=p3y, cz=p3z,
            hx=0.25 * s, hy=0.38 * s, hz=0.14 * s,
            col_top="alabaster", col_front="purple_lt", col_back="purple_dk",
            col_right="purple_dk", col_left="purple_lt", col_bottom="purple_dk",
            pitch_deg=torso_pitch + batch_pitch, yaw_offset_deg=torso_yaw,
        ))

    # ------------------------------------------------------------------
    # 6. Handoff Transfer Spark (crisp cyan + gold pixels on release)
    # ------------------------------------------------------------------
    if show_spark:
        sp_dist = 1.48 + spark_phase * 0.28
        sp_z = 0.62 + spark_phase * 0.24
        for idx_s, (oy, oz, col_s) in enumerate([
            ( 0.0,   0.0,  "cyan_hi"),
            (-0.42,  0.22, "gold_spark"),
            ( 0.42,  0.22, "gold_spark"),
            (-0.32, -0.20, "cyan"),
            ( 0.32, -0.20, "cyan"),
        ]):
            spx, spy, spz = on_torso(sp_dist, oy * (1.0 + 0.25 * spark_phase), sp_z + oz)
            parts.append(BoxPart(
                part_id=90 + idx_s,
                cx=spx, cy=spy, cz=spz,
                hx=0.09, hy=0.09, hz=0.09,
                col_top=col_s, col_front=col_s, col_back=col_s,
                col_right=col_s, col_left=col_s,
                is_emissive=True,
                is_spark=True,
            ))

    return parts


def render_authored_frame(cycle_id: str, frame_idx: int, yaw_deg: float, symmetric: bool) -> Image.Image:
    zb = ZBuffer(CELL_W, CELL_H)
    parts = build_courier_parts(cycle_id, frame_idx)
    for part in parts:
        render_box(zb, part, yaw_deg, symmetric_lighting=symmetric)

    # Convert z-buffer to crisp RGBA image with 1px dark ink pixel-art outline (4-neighbor)
    img = Image.new("RGBA", (CELL_W, CELL_H), (0, 0, 0, 0))
    px = img.load()
    ink = PALETTE["ink"]

    # First pass: interior filled pixels
    for y in range(CELL_H):
        row_off = y * CELL_W
        for x in range(CELL_W):
            col = zb.color[row_off + x]
            if col is not None:
                px[x, y] = (col[0], col[1], col[2], 255)

    # Second pass: 4-connected exterior 1px dark outline (skipping bright handoff sparks)
    outline_pixels = []
    for y in range(CELL_H):
        row_off = y * CELL_W
        for x in range(CELL_W):
            if zb.color[row_off + x] is not None:
                continue
            has_solid_neighbor = False
            for nx, ny in ((x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)):
                if 0 <= nx < CELL_W and 0 <= ny < CELL_H:
                    nidx = ny * CELL_W + nx
                    if zb.color[nidx] is not None and not zb.no_outline[nidx]:
                        has_solid_neighbor = True
                        break
            if has_solid_neighbor:
                outline_pixels.append((x, y))

    for x, y in outline_pixels:
        px[x, y] = (ink[0], ink[1], ink[2], 255)

    # Enforce strict horizontal pixel symmetry for front (S) and back (N) idle/symmetric stances
    # (for walk/patrol, left/right legs alternate naturally so only idle & handoff are symmetric)
    if symmetric and cycle_id in ("idle", "handoff"):
        for y in range(CELL_H):
            for x in range(CELL_W // 2):
                mx = CELL_W - 1 - x
                p_left = px[x, y]
                p_right = px[mx, y]
                # Mirror left half onto right half cleanly when either side is near-tie rounding
                if p_left[3] == 255:
                    px[mx, y] = p_left
                elif p_right[3] == 255:
                    px[x, y] = p_right

    return img


def mirror_frame_horizontal(img: Image.Image) -> Image.Image:
    return img.transpose(Image.Transpose.FLIP_LEFT_RIGHT)


# ---------------------------------------------------------------------------
# QA & Seam Verification Suite
# ---------------------------------------------------------------------------

def frame_diff_l1(a: Image.Image, b: Image.Image) -> float:
    """Mean per-pixel RGBA L1 difference over the union of non-transparent pixels (0..255 scale)."""
    pa = a.tobytes()
    pb = b.tobytes()
    total = 0
    active = 0
    for i in range(0, len(pa), 4):
        aa = pa[i + 3]
        ab = pb[i + 3]
        if aa == 0 and ab == 0:
            continue
        active += 1
        total += abs(pa[i] - pb[i]) + abs(pa[i + 1] - pb[i + 1]) + abs(pa[i + 2] - pb[i + 2]) + abs(aa - ab)
    if active == 0:
        return 0.0
    return total / (active * 4.0)


def measure_frame_bounds(img: Image.Image) -> Dict[str, int]:
    bbox = img.getbbox()
    if not bbox:
        return {"minX": 0, "minY": 0, "maxX": 0, "maxY": 0, "w": 0, "h": 0, "footY": 0}
    x0, y0, x1, y1 = bbox
    return {
        "minX": x0, "minY": y0, "maxX": x1 - 1, "maxY": y1 - 1,
        "w": x1 - x0, "h": y1 - y0, "footY": y1 - 1,
    }


def verify_palette_and_transparency(frames_by_cycle_dir: Dict[str, Dict[str, List[Image.Image]]]) -> Dict[str, object]:
    bad_alpha_count = 0
    off_palette_count = 0
    border_clip_count = 0
    used_colors = set()
    foot_ys = []
    heights = []

    for cid, dmap in frames_by_cycle_dir.items():
        for did, flist in dmap.items():
            for fidx, img in enumerate(flist):
                data = img.getdata()
                for idx, (r, g, b, a) in enumerate(data):
                    if a not in (0, 255):
                        bad_alpha_count += 1
                    elif a == 255:
                        used_colors.add((r, g, b))
                        if (r, g, b) not in PALETTE_RGB_SET:
                            off_palette_count += 1
                        x = idx % CELL_W
                        y = idx // CELL_W
                        if x == 0 or x == CELL_W - 1 or y == 0 or y == CELL_H - 1:
                            border_clip_count += 1
                if cid == "idle" and fidx == 0:
                    b = measure_frame_bounds(img)
                    foot_ys.append(b["footY"])
                    heights.append(b["h"])

    # Horizontal symmetry check on S and N idle frame 0
    sym_scores = {}
    for did in ("S", "N"):
        if did in frames_by_cycle_dir["idle"]:
            im = frames_by_cycle_dir["idle"][did][0]
            mir = mirror_frame_horizontal(im)
            diff = frame_diff_l1(im, mir)
            sym_scores[did] = round(max(0.0, 1.0 - diff / 255.0), 4)

    return {
        "cleanBinaryAlpha": bad_alpha_count == 0,
        "badAlphaPixels": bad_alpha_count,
        "lockedPalettePass": off_palette_count == 0,
        "offPalettePixels": off_palette_count,
        "usedPaletteColors": len(used_colors),
        "totalPaletteColors": len(PALETTE),
        "noBorderClipping": border_clip_count == 0,
        "borderClipPixels": border_clip_count,
        "idleFootYRange": [min(foot_ys), max(foot_ys)] if foot_ys else [0, 0],
        "idleHeightPxRange": [min(heights), max(heights)] if heights else [0, 0],
        "cardinalSymmetry": sym_scores,
    }


def compute_seam_checks(frames_by_cycle_dir: Dict[str, Dict[str, List[Image.Image]]]) -> Dict[str, object]:
    """Scenario-inspired loop seam scoring: seamRatio = diff(f[N-1], f[0]) / mean(diff(f[i], f[i+1]))."""
    loop_results: Dict[str, Dict[str, Dict[str, float]]] = {}
    worst_loop_ratio = 0.0

    for cyc in CYCLES:
        cid = cyc["id"]
        if not cyc["loop"]:
            continue
        loop_results[cid] = {}
        for did, flist in frames_by_cycle_dir[cid].items():
            internal = [frame_diff_l1(flist[i], flist[i + 1]) for i in range(len(flist) - 1)]
            mean_internal = sum(internal) / max(1, len(internal))
            seam = frame_diff_l1(flist[-1], flist[0])
            ratio = (seam / mean_internal) if mean_internal > 1e-6 else 0.0
            worst_loop_ratio = max(worst_loop_ratio, ratio)
            loop_results[cid][did] = {
                "meanInternalMotion": round(mean_internal, 3),
                "seamDelta": round(seam, 3),
                "seamRatio": round(ratio, 3),
            }

    # Handoff -> Idle return seam check (handoff[last] vs idle[0])
    handoff_return: Dict[str, Dict[str, float]] = {}
    max_return_delta = 0.0
    for did in frames_by_cycle_dir["handoff"]:
        h_frames = frames_by_cycle_dir["handoff"][did]
        i_frames = frames_by_cycle_dir["idle"][did]
        h_internal = [frame_diff_l1(h_frames[i], h_frames[i + 1]) for i in range(len(h_frames) - 1)]
        mean_h = sum(h_internal) / max(1, len(h_internal))
        ret_delta = frame_diff_l1(h_frames[-1], i_frames[0])
        ret_ratio = (ret_delta / mean_h) if mean_h > 1e-6 else 0.0
        max_return_delta = max(max_return_delta, ret_delta)
        handoff_return[did] = {
            "handoffEndToIdleStartDelta": round(ret_delta, 3),
            "handoffEndToIdleRatio": round(ret_ratio, 3),
            "exactIdleRestMatch": ret_delta < 0.001,
        }

    return {
        "formula": "seamRatio = L1_RGBA(frame[N-1], frame[0]) / mean(L1_RGBA(frame[i], frame[i+1]))",
        "maxAcceptableLoopSeamRatio": 1.25,
        "worstLoopSeamRatio": round(worst_loop_ratio, 3),
        "loopSeamPass": worst_loop_ratio <= 1.25,
        "maxHandoffToIdleDelta": round(max_return_delta, 3),
        "handoffReturnToIdlePass": max_return_delta < 0.5,
        "loops": loop_results,
        "handoffReturnToIdle": handoff_return,
    }


# ---------------------------------------------------------------------------
# Sheet Packing & Annotated Contact Sheet
# ---------------------------------------------------------------------------

def pack_sheet(dirs: List[dict], frames_by_dir: Dict[str, List[Image.Image]]) -> Image.Image:
    sheet = Image.new("RGBA", (CELL_W * FRAMES_PER_CYCLE, CELL_H * len(dirs)), (0, 0, 0, 0))
    for r, d in enumerate(dirs):
        for c, frame in enumerate(frames_by_dir[d["id"]]):
            sheet.paste(frame, (c * CELL_W, r * CELL_H))
    return sheet


def pack_unified_atlas(
    dirs: List[dict],
    frames_by_cycle_dir: Dict[str, Dict[str, List[Image.Image]]],
) -> Image.Image:
    total_rows = len(CYCLES) * len(dirs)
    atlas = Image.new("RGBA", (CELL_W * FRAMES_PER_CYCLE, CELL_H * total_rows), (0, 0, 0, 0))
    row = 0
    for cyc in CYCLES:
        cid = cyc["id"]
        for d in dirs:
            for c, frame in enumerate(frames_by_cycle_dir[cid][d["id"]]):
                atlas.paste(frame, (c * CELL_W, row * CELL_H))
            row += 1
    return atlas


def build_contact_sheet(
    frames_by_cycle_dir: Dict[str, Dict[str, List[Image.Image]]],
    qa: dict,
    seams: dict,
) -> Image.Image:
    """Create a crisp 2x-upscaled annotated visual QA sheet showing:
      - All 8 directions (marking 5 authored vs 3 mirrored) across key poses
      - Full 8-frame walk, handoff, idle, and patrol strips for SE (authored) and SW (mirrored)
      - Foot anchor guide line & locked 24-color palette bar
    """
    bg = (248, 250, 252, 255)
    card_bg = (255, 255, 255, 255)
    grid_col = (226, 232, 240, 255)
    ink = (15, 23, 42, 255)
    muted = (71, 85, 105, 255)
    anchor_col = (234, 88, 12, 180)

    W, H = 1240, 1080
    img = Image.new("RGBA", (W, H), bg)
    draw = ImageDraw.Draw(img)
    font = ImageFont.load_default()

    # Header
    draw.rectangle([0, 0, W, 68], fill=(15, 23, 42, 255))
    draw.text((24, 14), "ANVIL PACKET COURIER BOT - 8-DIRECTION ISOMETRIC ATLAS PROOF SHEET", fill=(248, 250, 252, 255), font=font)
    draw.text(
        (24, 38),
        f"64x64 shared canvas | Foot anchor ({FOOT_ANCHOR_X}, {FOOT_ANCHOR_Y}) | 5 authored (S, SE, E, NE, N) + 3 symmetric mirrors (NW, W, SW) | "
        f"Palette {qa['usedPaletteColors']}/{qa['totalPaletteColors']} | Worst loop seam {seams['worstLoopSeamRatio']}x | Handoff->Idle delta {seams['maxHandoffToIdleDelta']}",
        fill=(148, 163, 184, 255),
        font=font,
    )

    # Section 1: 8-Direction Turnaround Lineup (Idle, Walk f2, Handoff f3 spark) at 2x
    y0 = 86
    draw.text((24, y0), "1. EIGHT-DIRECTION TURNAROUND (5 AUTHORED + 3 SYMMETRIC MIRRORS) - 2x SCALE WITH FOOT ANCHOR LINE", fill=ink, font=font)
    y_cards = y0 + 22
    cell_box = 142
    for idx, d in enumerate(DIRECTIONS_8):
        x = 24 + idx * (cell_box + 8)
        is_mirror = d["source"] == "mirrored"
        border = (37, 99, 235, 255) if not is_mirror else (126, 34, 206, 255)
        draw.rectangle([x, y_cards, x + cell_box, y_cards + 178], fill=card_bg, outline=border, width=2)
        tag = f"{d['id']} ({'mirror ' + d['mirrorOf'] if is_mirror else 'authored'})"
        draw.text((x + 8, y_cards + 6), tag, fill=border, font=font)
        # Checkerboard subtle backdrop
        spr = frames_by_cycle_dir["walk"][d["id"]][2].resize((128, 128), Image.Resampling.NEAREST)
        sx, sy = x + 7, y_cards + 26
        # Foot anchor crosshair line
        ay = sy + FOOT_ANCHOR_Y * 2
        ax = sx + FOOT_ANCHOR_X * 2
        draw.line([(sx + 4, ay), (sx + 124, ay)], fill=anchor_col, width=1)
        draw.line([(ax, sy + 92), (ax, sy + 120)], fill=anchor_col, width=1)
        img.alpha_composite(spr, (sx, sy))
        seam_w = seams["loops"]["walk"][d["id"]]["seamRatio"]
        draw.text((x + 8, y_cards + 158), f"walk seam: {seam_w:.2f}x", fill=muted, font=font)

    # Section 2: All 4 Cycles (8 frames each) for SE (authored) at 2x
    y_sec2 = y_cards + 198
    draw.text((24, y_sec2), "2. FOUR CYCLES x 8 FRAMES (SE AUTHORED FACING) - WALK -> HANDOFF (RETURNS TO IDLE) -> IDLE -> PATROL", fill=ink, font=font)
    cur_y = y_sec2 + 22
    for cyc in CYCLES:
        cid = cyc["id"]
        draw.rectangle([24, cur_y, W - 24, cur_y + 150], fill=card_bg, outline=grid_col, width=1)
        fps = cyc["baseFps"]
        note = f"{cyc['label']} ({cid}) | 8f @ {fps:.0f}fps"
        if cid in seams["loops"]:
            note += f" | SE seam {seams['loops'][cid]['SE']['seamRatio']:.2f}x"
        elif cid == "handoff":
            note += f" | f7->idle[0] delta {seams['handoffReturnToIdle']['SE']['handoffEndToIdleStartDelta']:.2f}"
        draw.text((34, cur_y + 6), note, fill=ink, font=font)
        for fidx in range(FRAMES_PER_CYCLE):
            fx = 36 + fidx * 146
            fy = cur_y + 20
            draw.rectangle([fx, fy, fx + 128, fy + 124], outline=(241, 245, 249, 255), width=1)
            draw.line([(fx + 4, fy + FOOT_ANCHOR_Y * 2), (fx + 124, fy + FOOT_ANCHOR_Y * 2)], fill=anchor_col, width=1)
            spr = frames_by_cycle_dir[cid]["SE"][fidx].resize((128, 128), Image.Resampling.NEAREST)
            img.alpha_composite(spr, (fx, fy))
            draw.text((fx + 4, fy + 2), f"f{fidx}", fill=muted, font=font)
        cur_y += 160

    # Section 3: Locked Palette Swatches
    y_pal = cur_y + 6
    draw.text((24, y_pal), "3. LOCKED 24-COLOR ANVIL PALETTE", fill=ink, font=font)
    px0 = 24
    py0 = y_pal + 20
    sw_w = 48
    for idx, (name, rgb) in enumerate(PALETTE.items()):
        x = px0 + idx * (sw_w + 1)
        draw.rectangle([x, py0, x + sw_w - 3, py0 + 34], fill=(rgb[0], rgb[1], rgb[2], 255), outline=(15, 23, 42, 120), width=1)
        draw.text((x + 2, py0 + 38), rgb_to_hex(rgb)[1:], fill=muted, font=font)

    return img


# ---------------------------------------------------------------------------
# Main Generation Pipeline (Stage 1: 4-dir -> Stage 2: 8-dir)
# ---------------------------------------------------------------------------

def main() -> int:
    script_dir = Path(__file__).resolve().parent
    out_dir = script_dir.parent / "public" / "showcase" / "courier"
    sheets_dir = out_dir / "sheets"
    sheets_dir.mkdir(parents=True, exist_ok=True)

    # Step 1: Render 5 authored directions (2 diagonals first: SE, NE; then 3 cardinals: S, E, N)
    authored_order = ["SE", "NE", "S", "E", "N"]
    dir_lookup = {d["id"]: d for d in DIRECTIONS_8}

    frames_by_cycle_dir: Dict[str, Dict[str, List[Image.Image]]] = {
        cyc["id"]: {} for cyc in CYCLES
    }

    print("[Stage 1] Authoring 2 diagonal directions (SE, NE) + 2 symmetric mirrors (SW, NW)...")
    for did in ("SE", "NE"):
        d = dir_lookup[did]
        for cyc in CYCLES:
            cid = cyc["id"]
            frames_by_cycle_dir[cid][did] = [
                render_authored_frame(cid, f, d["yawDeg"], symmetric=d["symmetric"])
                for f in range(FRAMES_PER_CYCLE)
            ]
    for mirror_id, src_id in (("SW", "SE"), ("NW", "NE")):
        for cyc in CYCLES:
            cid = cyc["id"]
            frames_by_cycle_dir[cid][mirror_id] = [
                mirror_frame_horizontal(img) for img in frames_by_cycle_dir[cid][src_id]
            ]

    # Save Stage 1 4-dir atlas proof
    atlas_4dir = pack_unified_atlas(DIRECTIONS_4, frames_by_cycle_dir)
    atlas_4dir_path = out_dir / "anvil-courier-atlas-4dir.png"
    atlas_4dir.save(atlas_4dir_path, optimize=True)
    print(f"  wrote {atlas_4dir_path} ({atlas_4dir.width}x{atlas_4dir.height})")

    print("[Stage 2] Extending to 8 directions: authoring 3 cardinals (S, E, N) + 3rd mirror (W = mirror E)...")
    for did in ("S", "E", "N"):
        d = dir_lookup[did]
        for cyc in CYCLES:
            cid = cyc["id"]
            frames_by_cycle_dir[cid][did] = [
                render_authored_frame(cid, f, d["yawDeg"], symmetric=d["symmetric"])
                for f in range(FRAMES_PER_CYCLE)
            ]
    for cyc in CYCLES:
        cid = cyc["id"]
        frames_by_cycle_dir[cid]["W"] = [
            mirror_frame_horizontal(img) for img in frames_by_cycle_dir[cid]["E"]
        ]

    # Pack individual cycle sheets + unified 8-dir atlas
    for cyc in CYCLES:
        cid = cyc["id"]
        sheet = pack_sheet(DIRECTIONS_8, frames_by_cycle_dir[cid])
        sp = sheets_dir / f"{cid}.png"
        sheet.save(sp, optimize=True)
        print(f"  wrote {sp} ({sheet.width}x{sheet.height})")

    atlas_8dir = pack_unified_atlas(DIRECTIONS_8, frames_by_cycle_dir)
    atlas_8dir_path = out_dir / "anvil-courier-atlas.png"
    atlas_8dir.save(atlas_8dir_path, optimize=True)
    print(f"  wrote {atlas_8dir_path} ({atlas_8dir.width}x{atlas_8dir.height})")

    # Run automated QA & Loop Seam Checks
    qa = verify_palette_and_transparency(frames_by_cycle_dir)
    seams = compute_seam_checks(frames_by_cycle_dir)

    # Save annotated visual contact sheet
    contact = build_contact_sheet(frames_by_cycle_dir, qa, seams)
    contact_path = out_dir / "anvil-courier-contact-sheet.png"
    contact.save(contact_path, optimize=True)
    print(f"  wrote {contact_path} ({contact.width}x{contact.height})")

    # Assemble rich machine-readable atlas JSON metadata
    cycles_meta = {}
    for cyc_idx, cyc in enumerate(CYCLES):
        cid = cyc["id"]
        row_offset = cyc_idx * len(DIRECTIONS_8)
        rows = {}
        for dir_idx, d in enumerate(DIRECTIONS_8):
            did = d["id"]
            sheet_row = dir_idx
            atlas_row = row_offset + dir_idx
            rows[did] = {
                "atlasRow": atlas_row,
                "sheetRow": sheet_row,
                "y": atlas_row * CELL_H,
                "sheetY": sheet_row * CELL_H,
                "fps": cyc["fpsByDirection"][did],
                "frames": [
                    {
                        "index": f,
                        "x": f * CELL_W,
                        "y": atlas_row * CELL_H,
                        "w": CELL_W,
                        "h": CELL_H,
                    }
                    for f in range(FRAMES_PER_CYCLE)
                ],
            }
        cycles_meta[cid] = {
            "id": cid,
            "label": cyc["label"],
            "description": cyc["description"],
            "sheetUrl": f"/showcase/courier/sheets/{cid}.png",
            "frameCount": FRAMES_PER_CYCLE,
            "baseFps": cyc["baseFps"],
            "loop": cyc["loop"],
            "returnTo": cyc["returnTo"],
            "rows": rows,
        }

    metadata = {
        "schemaVersion": "anvil-courier-atlas/v1",
        "character": {
            "id": "anvil-courier-v1",
            "name": "Anvil Packet Courier Bot",
            "provenance": "100% original local procedural 3D-projected isometric pixel art (Python + Pillow), inspired by Scenario Iso Cycles pipeline",
        },
        "atlas": {
            "url": "/showcase/courier/anvil-courier-atlas.png",
            "atlas4DirUrl": "/showcase/courier/anvil-courier-atlas-4dir.png",
            "contactSheetUrl": "/showcase/courier/anvil-courier-contact-sheet.png",
            "width": atlas_8dir.width,
            "height": atlas_8dir.height,
            "cellWidth": CELL_W,
            "cellHeight": CELL_H,
            "footAnchor": {"x": FOOT_ANCHOR_X, "y": FOOT_ANCHOR_Y},
            "pixelArt": True,
            "framesPerCycle": FRAMES_PER_CYCLE,
            "totalFrames": len(CYCLES) * len(DIRECTIONS_8) * FRAMES_PER_CYCLE,
        },
        "stages": {
            "stage1_4dir": {
                "authored": ["SE", "NE"],
                "mirrored": {"SW": "SE", "NW": "NE"},
                "directions": [d["id"] for d in DIRECTIONS_4],
            },
            "stage2_8dir": {
                "authored": ["S", "SE", "E", "NE", "N"],
                "mirrored": {"NW": "NE", "W": "E", "SW": "SE"},
                "directions": [d["id"] for d in DIRECTIONS_8],
            },
        },
        "directions": DIRECTIONS_8,
        "palette": {
            "count": len(PALETTE),
            "colors": {k: rgb_to_hex(v) for k, v in PALETTE.items()},
        },
        "cycles": cycles_meta,
        "qa": qa,
        "seamChecks": seams,
    }

    meta_path = out_dir / "anvil-courier-atlas.json"
    meta_path.write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf-8")
    print(f"  wrote {meta_path}")

    print("\n=== QA & SEAM CHECK SUMMARY ===")
    print(json.dumps({"qa": qa, "seamSummary": {
        "worstLoopSeamRatio": seams["worstLoopSeamRatio"],
        "loopSeamPass": seams["loopSeamPass"],
        "maxHandoffToIdleDelta": seams["maxHandoffToIdleDelta"],
        "handoffReturnToIdlePass": seams["handoffReturnToIdlePass"],
    }}, indent=2))

    ok = (
        qa["cleanBinaryAlpha"]
        and qa["lockedPalettePass"]
        and qa["noBorderClipping"]
        and seams["loopSeamPass"]
        and seams["handoffReturnToIdlePass"]
    )
    if not ok:
        print("ERROR: QA or seam checks failed!", file=sys.stderr)
        return 1
    print("ALL QA & SEAM CHECKS PASSED!")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
