use serde::{Deserialize, Serialize};

/// 3-face isometric shading palette used across the procedural Canvas2D isometric viewport.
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
