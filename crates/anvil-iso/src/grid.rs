use serde::{Deserialize, Serialize};

/// Exact isometric basis vectors from `anvil-part-00` (`1 cell = 10`) in
/// `anvil-agents-parts.excalidrawlib`:
/// - `+x` moves `( +10.4, +6.0 )` (down-right along conveyor belts)
/// - `+y` moves `( -10.4, +6.0 )` (down-left across parallel lanes)
/// - `+z` moves `(   0.0, -12.0 )` (straight up when stacking messages or jobs)
pub const CELL_X_DX: f64 = 10.4;
pub const CELL_X_DY: f64 = 6.0;
pub const CELL_Y_DX: f64 = -10.4;
pub const CELL_Y_DY: f64 = 6.0;
pub const CELL_Z_DX: f64 = 0.0;
pub const CELL_Z_DY: f64 = -12.0;

/// 2D Excalidraw canvas coordinate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenPoint {
    pub x: f64,
    pub y: f64,
}

impl ScreenPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn offset(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }

    pub fn shift_iso(self, coord: IsoCoord) -> Self {
        let delta = coord.to_screen_delta();
        self.offset(delta.x, delta.y)
    }
}

/// 3D isometric grid coordinate in cells matching `anvil-agents-parts.excalidrawlib`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct IsoCoord {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl IsoCoord {
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// Project cell offsets `(x, y, z)` into pixel deltas `(dx, dy)` on the Excalidraw canvas.
    pub fn to_screen_delta(self) -> ScreenPoint {
        ScreenPoint {
            x: self.x * CELL_X_DX + self.y * CELL_Y_DX + self.z * CELL_Z_DX,
            y: self.x * CELL_X_DY + self.y * CELL_Y_DY + self.z * CELL_Z_DY,
        }
    }

    /// Exact inverse isometric projection from a 2D canvas delta `(dx, dy)` back into
    /// `(x, y)` cell coordinates on the horizontal plane `z`.
    ///
    /// Solves:
    /// `dx = 10.4 * (x - y)`
    /// `dy =  6.0 * (x + y) - 12.0 * z`
    pub fn from_screen_delta(dx: f64, dy: f64, z: f64) -> Self {
        let diff = dx / CELL_X_DX; // x - y
        let sum = (dy - z * CELL_Z_DY) / CELL_X_DY; // x + y
        Self {
            x: 0.5 * (sum + diff),
            y: 0.5 * (sum - diff),
            z,
        }
    }

    /// Project from a world anchor origin onto the Excalidraw canvas.
    pub fn project_from(self, origin: ScreenPoint) -> ScreenPoint {
        origin.shift_iso(self)
    }

    /// Inverse-project a world canvas point back into `(x, y, z)` relative to `origin`.
    pub fn unproject_from(point: ScreenPoint, origin: ScreenPoint, z: f64) -> Self {
        Self::from_screen_delta(point.x - origin.x, point.y - origin.y, z)
    }

    /// Snap `(x, y)` to the nearest isometric grid increment (`step = 1.0` for 1-cell grid).
    pub fn snap_xy(self, step: f64) -> Self {
        let s = if step > 0.0 { step } else { 1.0 };
        Self {
            x: (self.x / s).round() * s,
            y: (self.y / s).round() * s,
            z: self.z,
        }
    }

    pub fn add(self, dx: f64, dy: f64, dz: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            z: self.z + dz,
        }
    }
}
