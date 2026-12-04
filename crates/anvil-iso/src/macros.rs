/// Generates the strongly-typed [`IsoPart`](crate::parts::IsoPart) catalog directly
/// bound to every item ID in `anvil-agents-parts.excalidrawlib`.
///
/// Using this macro ensures every part referenced in [`iso_behaviors!`] is checked
/// at compile time and carries its exact library ID, display name, and category.
#[macro_export]
macro_rules! iso_part_catalog {
    (
        $(
            $variant:ident => ($id:literal, $name:literal, $category:literal)
        ),* $(,)?
    ) => {
        /// Compile-time typed reference to every part in `anvil-agents-parts.excalidrawlib`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum IsoPart {
            $( $variant, )*
        }

        /// Metadata entry exposed to the browser HUD so users can browse and reassign all 82 parts.
        #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub struct PartCatalogEntry {
            pub part: IsoPart,
            pub id: &'static str,
            pub name: &'static str,
            pub category: &'static str,
        }

        impl IsoPart {
            /// Exact `libraryItems[i].id` inside `anvil-agents-parts.excalidrawlib`.
            pub const fn id(self) -> &'static str {
                match self {
                    $( Self::$variant => $id, )*
                }
            }

            /// Human-readable part label from `anvil-agents-parts.excalidrawlib`.
            pub const fn name(self) -> &'static str {
                match self {
                    $( Self::$variant => $name, )*
                }
            }

            /// Visual palette row (`grid`, `floors`, `belts`, `ground`, `moving`, `machines`, `memory`, `lane_kit`, `colours`, `arrows`).
            pub const fn category(self) -> &'static str {
                match self {
                    $( Self::$variant => $category, )*
                }
            }

            /// Look up a typed part from its `.excalidrawlib` item ID (e.g. `"anvil-part-26"`).
            pub fn from_id(id: &str) -> Option<Self> {
                match id {
                    $( $id => Some(Self::$variant), )*
                    _ => None,
                }
            }

            /// Complete ordered catalog of all parts bound by this macro.
            pub const fn catalog() -> &'static [PartCatalogEntry] {
                &[
                    $(
                        PartCatalogEntry {
                            part: Self::$variant,
                            id: $id,
                            name: $name,
                            category: $category,
                        },
                    )*
                ]
            }
        }
    };
}

/// Declarative Rust DSL mapping runtime domain events (`VizEventKind`) to
/// isometric Excalidraw scene mutations (`BehaviorRule`).
///
/// Compiles straight into both native Rust (`anvil-viz-server`) and WebAssembly
/// (`WasmIsoBridge`), while also emitting a formatted Rust preview string so the
/// browser UI can display the exact macro specification driving the live canvas.
#[macro_export]
macro_rules! iso_behaviors {
    (
        $(
            on $event:ident => [
                $(
                    $op:ident ( $zone:ident , $part:ident , label = $template:literal )
                ),* $(,)?
            ]
        ),* $(,)?
    ) => {{
        let mut rules: Vec<$crate::rules::BehaviorRule> = Vec::new();
        $(
            let mut slot_idx: usize = 0;
            $(
                rules.push($crate::rules::BehaviorRule {
                    id: format!("{}_{}", $crate::events::VizEventKind::$event.as_str(), slot_idx),
                    event: $crate::events::VizEventKind::$event,
                    zone: $crate::rules::IsoZone::$zone,
                    part: $crate::parts::IsoPart::$part,
                    op: $crate::rules::BehaviorOp::$op,
                    label_template: $template.to_string(),
                    enabled: true,
                });
                slot_idx += 1;
            )*
            let _ = slot_idx;
        )*
        $crate::rules::BehaviorRuleSet::from_rules(rules)
    }};
}

/// Ergonomic instrumentation macro to feed typed [`VizEvent`](crate::events::VizEvent)s
/// into any scene engine or event sink from Rust code.
///
/// Example:
/// ```ignore
/// iso_emit!(engine, MessageStored { seq: 1, id: "msg-1".into(), content: "hi".into(), sender: "user".into() });
/// ```
#[macro_export]
macro_rules! iso_emit {
    ($sink:expr, $variant:ident { $($field:ident : $value:expr),* $(,)? }) => {{
        $sink.apply($crate::events::VizEvent::$variant {
            $( $field: $value, )*
        })
    }};
    ($sink:expr, $event:expr) => {{
        $sink.apply($event)
    }};
}

/// Houdini-style declarative isometric node graph layout macro.
///
/// Binds named draggable factory nodes (`"ingress"`, `"history"`, `"global"`, `"project:0"`, etc.)
/// to exact integer `(x, y, z)` isometric cell coordinates. When dragged in Excalidraw and released,
/// each node snaps back to this lattice via [`IsoCoord::snap_xy`](crate::grid::IsoCoord::snap_xy).
#[macro_export]
macro_rules! iso_graph {
    (
        $(
            node $name:literal @ ( $x:expr , $y:expr , $z:expr )
        ),* $(,)?
    ) => {{
        let mut anchors = ::std::collections::BTreeMap::<String, $crate::grid::IsoCoord>::new();
        $(
            anchors.insert(
                $name.to_string(),
                $crate::grid::IsoCoord::new($x as f64, $y as f64, $z as f64),
            );
        )*
        anchors
    }};
}
