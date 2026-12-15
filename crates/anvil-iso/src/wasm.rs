use serde::Serialize;
use wasm_bindgen::prelude::*;

use crate::events::VizEvent;
use crate::parts::IsoPart;
use crate::render_ir::RenderScene;
use crate::rules::BehaviorRule;
use crate::scene::{
    AgentProfileSyncViz, BuildingModelsStateViz, ComposableContextsStateViz, DaemonTopologyViz,
    IsoSceneEngine, SceneMode, SceneTelemetry,
};
use crate::{DEFAULT_LIBRARY_JSON, DEFAULT_REDRAW_JSON};

#[derive(Serialize)]
struct RenderBundle {
    scene: RenderScene,
    telemetry: SceneTelemetry,
}

/// Browser-facing WebAssembly bridge wrapping our Rust Houdini-style [`IsoSceneEngine`],
/// [`iso_graph!`](crate::iso_graph) node layout, and [`iso_behaviors!`](crate::iso_behaviors) rules.
#[wasm_bindgen]
pub struct WasmIsoBridge {
    engine: IsoSceneEngine,
    /// Native Rust event log so time-travel scrubbing (`seek_to_bundle_json`) replays in Rust
    /// memory without JS<->WASM JSON round-trips or legacy Excalidraw document rebuilds.
    events: Vec<VizEvent>,
    cursor: usize,
}

#[wasm_bindgen]
impl WasmIsoBridge {
    /// Create a live isometric Excalidraw scene mutator pre-loaded with all 82 parts
    /// from `anvil-agents-parts.excalidrawlib` and `anvil-agents-iso-redraw.excalidraw`.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<WasmIsoBridge, JsValue> {
        let engine = IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, Some(DEFAULT_REDRAW_JSON))
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(Self {
            engine,
            events: Vec::new(),
            cursor: 0,
        })
    }

    /// Return `{ scene, telemetry }` in a single JS<->WASM call (zero legacy Excalidraw work).
    pub fn render_bundle_json(&self) -> Result<String, JsValue> {
        let bundle = RenderBundle {
            scene: self.engine.render_scene(),
            telemetry: self.engine.telemetry(),
        };
        serde_json::to_string(&bundle).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Replace the stored Rust event timeline in ONE JSON parse (e.g., WS snapshot or recording load).
    /// Resets engine state to cursor 0; call `seek_to_bundle_json(target)` to render the desired frame.
    pub fn load_events_json(&mut self, events_json: &str) -> Result<usize, JsValue> {
        let parsed: Vec<VizEvent> =
            serde_json::from_str(events_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.events = parsed;
        self.engine.reset_state();
        self.cursor = 0;
        Ok(self.events.len())
    }

    /// Append one serialized [`VizEvent`] onto the Rust timeline without rebuilding any scene JSON.
    pub fn push_event_json(&mut self, event_json: &str) -> Result<usize, JsValue> {
        let event: VizEvent =
            serde_json::from_str(event_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.events.push(event);
        Ok(self.events.len())
    }

    /// Seek the Rust engine cleanly to `target_cursor` (`0..=events.len()`) in native Rust memory
    /// — O(Δ) forward, fast native replay on rewind, zero JSON re-parsing and zero Excalidraw
    /// element building — then return `{ scene, telemetry }` ONCE.
    pub fn seek_to_bundle_json(&mut self, target_cursor: usize) -> Result<String, JsValue> {
        let clamped = target_cursor.min(self.events.len());
        if clamped < self.cursor {
            self.engine.reset_state();
            self.cursor = 0;
        }
        let delta = clamped.saturating_sub(self.cursor);
        if delta > 1 {
            self.engine.set_defer_layout_reflow(true);
        }
        while self.cursor < clamped {
            let ev = self.events[self.cursor].clone();
            self.engine.apply(ev);
            self.cursor += 1;
        }
        if delta > 1 {
            self.engine.set_defer_layout_reflow(false);
        }
        self.render_bundle_json()
    }

    /// Apply a transient live event (such as `burst_window_tick`) directly to the engine without
    /// storing it in the replay timeline or building unused Excalidraw elements.
    pub fn apply_transient_event_json(&mut self, event_json: &str) -> Result<(), JsValue> {
        let event: VizEvent =
            serde_json::from_str(event_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.apply(event);
        Ok(())
    }

    /// Clear stored timeline events and reset engine state, returning fresh `{ scene, telemetry }`.
    pub fn clear_events_bundle_json(&mut self) -> Result<String, JsValue> {
        self.events.clear();
        self.cursor = 0;
        self.engine.reset_state();
        self.render_bundle_json()
    }

    /// Update the live daemon cluster topology (role, term, peers) rendered as external off-grid
    /// cables plugging into the Leader Intake Port. Pass `"null"` to clear (e.g. during replay).
    pub fn set_daemon_topology_bundle_json(&mut self, topology_json: &str) -> Result<String, JsValue> {
        let topology: Option<DaemonTopologyViz> =
            serde_json::from_str(topology_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_daemon_topology(topology);
        self.render_bundle_json()
    }

    /// Update the live application-level Composable Contexts (Laws, Guardrails, Guidance) and
    /// per-project override state rendered on `contexts_hub` with overhead target wires.
    pub fn set_composable_contexts_bundle_json(
        &mut self,
        state_json: &str,
    ) -> Result<String, JsValue> {
        let state: ComposableContextsStateViz =
            serde_json::from_str(state_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_composable_contexts_state(state);
        self.render_bundle_json()
    }

    /// Synchronize the live Shared Agent Hall roster (`*`) directly into `agent_hall` bays
    /// without mutating the event log (keeps seeded built-ins like `human-trier` and
    /// `videographer` visible even on fresh or archived event logs).
    pub fn set_agent_profiles_bundle_json(
        &mut self,
        profiles_json: &str,
    ) -> Result<String, JsValue> {
        let profiles: Vec<AgentProfileSyncViz> =
            serde_json::from_str(profiles_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_agent_profiles(profiles);
        self.render_bundle_json()
    }

    /// Update live per-building LLM model overrides + control-plane default model so every AI
    /// building's `ModelTag` pill and interactive game menu reflects the active model immediately.
    pub fn set_building_models_bundle_json(
        &mut self,
        state_json: &str,
    ) -> Result<String, JsValue> {
        let state: BuildingModelsStateViz =
            serde_json::from_str(state_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_building_models_state(state);
        self.render_bundle_json()
    }

    /// Raw `.excalidrawlib` JSON so Excalidraw can import all 82 isometric parts into its library drawer.
    pub fn library_json(&self) -> String {
        self.engine.library().raw_json().to_string()
    }

    /// JSON list of all 82 strongly-typed parts (`part`, `id`, `name`, `category`).
    pub fn part_catalog_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(IsoPart::catalog()).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Complete minimalist Houdini [`RenderScene`](crate::render_ir::RenderScene) JSON for
    /// our custom 60fps Canvas2D viewport (world iso cells + hover tooltips + drag footprints).
    pub fn render_scene_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(&self.engine.render_scene())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// 1-click export of the current live scene as a standalone `.excalidraw` v2 JSON file.
    pub fn export_excalidraw_json(&self) -> Result<String, JsValue> {
        serde_json::to_string_pretty(&self.engine.export_excalidraw_document())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Current Excalidraw v2 elements array ready for `excalidrawAPI.updateScene({ elements })`.
    pub fn scene_elements_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(&self.engine.render_elements())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Live telemetry snapshot (counts, active burst timer, last cutoff, grid settings).
    pub fn telemetry_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(&self.engine.telemetry())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Reconstructed full historical state at the current scrubbed timeline cursor (`ANV-24`):
    /// projects, agents, KB docs & contents, workspace changes, tasks, active instructions,
    /// model responses, and machine placement decisions.
    pub fn inspect_state_at_cursor_json(&self) -> Result<String, JsValue> {
        let snap = self
            .engine
            .inspect_state_at_cursor(self.cursor, self.events.len());
        serde_json::to_string(&snap).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Apply one serialized [`VizEvent`] JSON string and return the mutated Excalidraw elements JSON.
    pub fn apply_event_json(&mut self, event_json: &str) -> Result<String, JsValue> {
        let event: VizEvent =
            serde_json::from_str(event_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.apply(event);
        self.scene_elements_json()
    }

    /// Switch canvas mode (`"procedural_grid"`, `"live_stage"`, or `"redraw_overlay"`).
    pub fn set_mode(&mut self, mode: &str) -> Result<String, JsValue> {
        let parsed = match mode {
            "live_stage" => SceneMode::LiveStage,
            "redraw_overlay" => SceneMode::RedrawOverlay,
            _ => SceneMode::ProceduralGrid,
        };
        self.engine.set_mode(parsed);
        self.scene_elements_json()
    }

    /// Toggle the isometric diamond lattice background grid (fast Canvas2D path).
    pub fn set_show_grid_bundle(&mut self, show: bool) -> Result<String, JsValue> {
        self.engine.set_show_grid(show);
        self.render_bundle_json()
    }

    /// Toggle the isometric diamond lattice background grid.
    pub fn set_show_grid(&mut self, show: bool) -> Result<String, JsValue> {
        self.engine.set_show_grid(show);
        self.scene_elements_json()
    }

    /// App-level toggle to show or hide the 3D isometric filesystem tree islands.
    pub fn set_show_fs_tree(&mut self, show: bool) -> Result<String, JsValue> {
        self.engine.set_show_fs_tree(show);
        self.render_scene_json()
    }

    /// Replace the set of visually hidden project mat IDs (JSON array of strings) and return updated scene JSON.
    pub fn set_hidden_projects_json(&mut self, hidden_json: &str) -> Result<String, JsValue> {
        let ids: Vec<String> = serde_json::from_str(hidden_json)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_hidden_projects(ids);
        self.render_scene_json()
    }

    /// Toggle visual visibility for a single project mat on the isometric floor and return updated scene JSON.
    pub fn toggle_project_hidden(&mut self, project_id: &str) -> Result<String, JsValue> {
        self.engine.toggle_project_hidden(project_id);
        self.render_scene_json()
    }

    /// Visually focus only on `project_id` by hiding all other project mats, and return updated scene JSON.
    pub fn focus_only_project(&mut self, project_id: &str) -> Result<String, JsValue> {
        self.engine.focus_only_project(project_id);
        self.render_scene_json()
    }

    /// Restore visual visibility for all project mats and return updated scene JSON.
    pub fn show_all_projects(&mut self) -> Result<String, JsValue> {
        self.engine.show_all_projects();
        self.render_scene_json()
    }

    /// Fold or unfold an individual directory inside a project's node filesystem tree.
    pub fn toggle_fs_folder(
        &mut self,
        project_id: &str,
        folder_path: &str,
        worker_id: Option<String>,
    ) -> Result<String, JsValue> {
        self.engine
            .toggle_fs_folder_for(project_id, worker_id.as_deref(), folder_path);
        self.render_scene_json()
    }

    /// Fold or unfold all folders inside a project's node filesystem tree (`Fold All` / `Unfold All`).
    pub fn set_fs_fold_all(
        &mut self,
        project_id: &str,
        folded: bool,
        worker_id: Option<String>,
    ) -> Result<String, JsValue> {
        self.engine
            .set_fs_fold_all_for(project_id, worker_id.as_deref(), folded);
        self.render_scene_json()
    }

    /// Stage a specific git worktree onto the project's node island 3D stage and return updated scene JSON.
    pub fn select_worktree(
        &mut self,
        project_id: &str,
        worktree_path: &str,
        worker_id: Option<String>,
    ) -> Result<String, JsValue> {
        let _ = self
            .engine
            .select_worktree_for(project_id, worker_id.as_deref(), worktree_path);
        self.render_scene_json()
    }

    /// Step the project's node 3D Worktrees Board selection up (`delta < 0`) or down (`delta > 0`),
    /// changing the staged worktree on that node island, and return updated scene JSON.
    pub fn step_worktree(
        &mut self,
        project_id: &str,
        delta: i32,
        worker_id: Option<String>,
    ) -> Result<String, JsValue> {
        let _ = self
            .engine
            .step_worktree_for(project_id, worker_id.as_deref(), delta);
        self.render_scene_json()
    }

    /// Return the currently staged git worktree path for `(project_id, worker_id)` (or `undefined`).
    pub fn staged_worktree_path(
        &self,
        project_id: &str,
        worker_id: Option<String>,
    ) -> Option<String> {
        self.engine
            .staged_worktree_path_for(project_id, worker_id.as_deref())
    }

    /// Return the latest recorded diff preview JSON (if any) for `(project_id, path, worker_id)` for offline/replay Visual Diff.
    pub fn fs_diff_preview_json(
        &self,
        project_id: &str,
        path: &str,
        worker_id: Option<String>,
    ) -> Result<String, JsValue> {
        serde_json::to_string(&self.engine.fs_diff_preview_for(
            project_id,
            worker_id.as_deref(),
            path,
        ))
        .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Set the isometric drag-end snap increment in cells (fast Canvas2D path).
    pub fn set_snap_step_bundle(&mut self, step: f64) -> Result<String, JsValue> {
        self.engine.set_snap_step(step);
        self.render_bundle_json()
    }

    /// Set the isometric drag-end snap increment in cells (e.g. `1.0` or `2.0`).
    pub fn set_snap_step(&mut self, step: f64) -> Result<String, JsValue> {
        self.engine.set_snap_step(step);
        self.scene_elements_json()
    }

    /// Snap a dragged node by raw screen pixel delta `(dx, dy)` (at zoom=1.0), returning the
    /// updated Houdini [`RenderScene`] JSON.
    pub fn snap_node_delta_scene(
        &mut self,
        node_id: &str,
        screen_dx: f64,
        screen_dy: f64,
    ) -> Result<String, JsValue> {
        let _ = self.engine.snap_node_delta(node_id, screen_dx, screen_dy);
        self.render_scene_json()
    }

    /// Called on Excalidraw drag end (`onPointerUp`): inverse-projects the screen delta `(dx, dy)`
    /// for `node_id`, snaps onto the exact isometric lattice, and returns the re-snapped scene JSON!
    pub fn snap_node_delta(
        &mut self,
        node_id: &str,
        screen_dx: f64,
        screen_dy: f64,
    ) -> Result<String, JsValue> {
        let _ = self.engine.snap_node_delta(node_id, screen_dx, screen_dy);
        self.scene_elements_json()
    }

    /// Current snapped `(x, y, z)` iso coordinates for every draggable node.
    pub fn node_anchors_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(self.engine.node_anchors())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Reset all node coordinates back to the default `iso_graph!` layout (fast Canvas2D path).
    pub fn reset_layout_bundle(&mut self) -> Result<String, JsValue> {
        self.engine.reset_layout();
        self.render_bundle_json()
    }

    /// Reset all node coordinates back to the default `iso_graph!` layout.
    pub fn reset_layout(&mut self) -> Result<String, JsValue> {
        self.engine.reset_layout();
        self.scene_elements_json()
    }

    /// Clear runtime events/stacks while keeping active behavior rules & snapped node layout.
    pub fn reset_state(&mut self) -> Result<String, JsValue> {
        self.engine.reset_state();
        self.scene_elements_json()
    }

    /// Return all active [`BehaviorRule`]s as JSON for the browser Behavior Studio panel.
    pub fn rules_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(&self.engine.rules().rules)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Reassign an event's isometric library part / behavior live (fast Canvas2D path).
    pub fn update_rule_bundle_json(&mut self, rule_json: &str) -> Result<String, JsValue> {
        let rule: BehaviorRule =
            serde_json::from_str(rule_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_rule(rule);
        self.render_bundle_json()
    }

    /// Reset all behavior bindings back to the Rust `iso_behaviors!` defaults (fast Canvas2D path).
    pub fn reset_rules_bundle(&mut self) -> Result<String, JsValue> {
        self.engine.reset_rules();
        self.render_bundle_json()
    }

    /// Reassign an event's isometric library part / behavior live and return updated scene JSON.
    pub fn update_rule_json(&mut self, rule_json: &str) -> Result<String, JsValue> {
        let rule: BehaviorRule =
            serde_json::from_str(rule_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine.set_rule(rule);
        self.scene_elements_json()
    }

    /// Reset all behavior bindings back to the Rust `iso_behaviors!` defaults.
    pub fn reset_rules(&mut self) -> Result<String, JsValue> {
        self.engine.reset_rules();
        self.scene_elements_json()
    }

    /// Render the active behavior table + snapped node graph as copy-pasteable Rust macro code!
    pub fn macro_source_preview(&self) -> String {
        format!(
            "{}\n{}",
            self.engine.render_graph_macro_source(),
            self.engine.rules().render_macro_source()
        )
    }
}
