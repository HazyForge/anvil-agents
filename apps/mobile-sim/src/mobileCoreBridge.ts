import initWasm, { WasmMobileChatReducer } from "./wasm-pkg/anvil_mobile_core";
import type { MobileChatSnapshot, SimScenarioId } from "./types";

const DEST = "local_chat";

let wasmInitPromise: Promise<unknown> | null = null;
function ensureWasm(): Promise<unknown> {
  if (!wasmInitPromise) {
    wasmInitPromise = initWasm();
  }
  return wasmInitPromise;
}

export type SnapshotListener = (snapshot: MobileChatSnapshot) => void;

/**
 * Simulator driver backed by the canonical Rust `anvil-mobile-core` WASM reducer.
 *
 * Drives the exact same `MobileChatStore` state machine that UniFFI exposes to SwiftUI on iPhone,
 * supporting both Live Daemon HTTP/WS connections (e.g. `http://127.0.0.1:4180`) and deterministic
 * interactive mock scenarios for rapid UI iteration.
 */
export class MobileSimController {
  private reducer: WasmMobileChatReducer | null = null;
  private listeners = new Set<SnapshotListener>();
  private ws: WebSocket | null = null;
  private reconnectTimer: number | null = null;
  private mode: SimScenarioId = "ubuntu_leader_multi_host";
  private baseUrl = "http://127.0.0.1:4180";
  private bearerToken = "";
  private deviceLabel = "iPhone 16 Pro (Sim)";
  private mockSeq = 100;

  async init(): Promise<MobileChatSnapshot> {
    await ensureWasm();
    this.reducer = new WasmMobileChatReducer(DEST);
    this.loadScenario("ubuntu_leader_multi_host");
    return this.snapshot();
  }

  subscribe(fn: SnapshotListener): () => void {
    this.listeners.add(fn);
    if (this.reducer) fn(this.snapshot());
    return () => this.listeners.delete(fn);
  }

  snapshot(): MobileChatSnapshot {
    if (!this.reducer) {
      throw new Error("MobileSimController not initialized");
    }
    return JSON.parse(this.reducer.snapshot_json()) as MobileChatSnapshot;
  }

  getMode(): SimScenarioId {
    return this.mode;
  }

  private emit() {
    if (!this.reducer) return;
    const snap = this.snapshot();
    for (const fn of this.listeners) fn(snap);
  }

  private stopLiveTransport() {
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.ws) {
      try {
        this.ws.close();
      } catch {
        // ignore
      }
      this.ws = null;
    }
  }

  private authHeaders(): Record<string, string> {
    const h: Record<string, string> = { "Content-Type": "application/json" };
    if (this.bearerToken.trim()) {
      h["Authorization"] = `Bearer ${this.bearerToken.trim()}`;
    }
    return h;
  }

  async pairWithCode(
    baseUrl: string,
    code: string,
    deviceLabel: string
  ): Promise<{ baseUrl: string; token: string; deviceLabel: string }> {
    const normalized = baseUrl.trim().replace(/\/+$/, "");
    const res = await fetch(`${normalized}/v1/pair/claim`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        code: code.trim().toUpperCase(),
        label: deviceLabel.trim() || "iPhone Sim",
        surface: "mobile",
      }),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok || !data.token) {
      throw new Error(data.error || `Pairing failed (HTTP ${res.status})`);
    }
    return {
      baseUrl: normalized,
      token: data.token,
      deviceLabel: data.device?.label || deviceLabel,
    };
  }

  async connectLive(baseUrl: string, bearerToken: string, deviceLabel = "iPhone 16 Pro (Sim)") {
    this.stopLiveTransport();
    this.mode = "live";
    this.baseUrl = baseUrl.trim().replace(/\/+$/, "");
    this.bearerToken = bearerToken.trim();
    this.deviceLabel = deviceLabel;
    if (!this.reducer) return;

    this.reducer.reset_for_connection(this.baseUrl, this.deviceLabel);
    this.emit();

    try {
      const [hRes, cRes, tRes, pRes] = await Promise.all([
        fetch(`${this.baseUrl}/v1/health`, { headers: this.authHeaders() }),
        fetch(`${this.baseUrl}/v1/cluster`, { headers: this.authHeaders() }),
        fetch(`${this.baseUrl}/v1/chat/timeline?destination=${encodeURIComponent(DEST)}&limit=50`, {
          headers: this.authHeaders(),
        }),
        fetch(`${this.baseUrl}/v1/chat/pending?destination=${encodeURIComponent(DEST)}`, {
          headers: this.authHeaders(),
        }),
      ]);

      if (cRes.status === 401 || tRes.status === 401) {
        this.reducer.set_phase("auth_failed", "Daemon rejected token (401 Unauthorized)");
        this.emit();
        return;
      }

      const healthJson = hRes.ok ? await hRes.text() : undefined;
      const clusterJson = cRes.ok ? await cRes.text() : undefined;
      this.reducer.apply_health_and_cluster_json(healthJson, clusterJson);

      if (tRes.ok) {
        this.reducer.apply_timeline_page_json(await tRes.text(), false);
      }
      if (pRes.ok) {
        const parsed = await pRes.json();
        this.reducer.set_pending_replies_json(JSON.stringify(parsed.items ?? []));
      }
      this.emit();
      this.openLiveWebSocket();
    } catch (err) {
      this.reducer.set_phase("reconnecting", err instanceof Error ? err.message : String(err));
      this.emit();
      this.reconnectTimer = window.setTimeout(() => {
        if (this.mode === "live") {
          void this.connectLive(this.baseUrl, this.bearerToken, this.deviceLabel);
        }
      }, 2500);
    }
  }

  private openLiveWebSocket() {
    if (!this.reducer) return;
    const wsBase = this.baseUrl.replace(/^https:/, "wss:").replace(/^http:/, "ws:");
    const wsUrl = this.bearerToken
      ? `${wsBase}/v1/ws?token=${encodeURIComponent(this.bearerToken)}`
      : `${wsBase}/v1/ws`;
    const ws = new WebSocket(wsUrl);
    this.ws = ws;

    ws.onopen = () => {
      ws.send(
        JSON.stringify({
          request_id: "sim-hello",
          op: "hello",
          protocol_version: 1,
          client: {
            client_id: `sim-${Math.random().toString(36).slice(2, 10)}`,
            surface: "mobile",
            label: this.deviceLabel,
          },
          ...(this.bearerToken ? { token: this.bearerToken } : {}),
        })
      );
    };

    ws.onmessage = (ev) => {
      if (!this.reducer) return;
      let frame: Record<string, unknown>;
      try {
        frame = JSON.parse(String(ev.data));
      } catch {
        return;
      }
      if (frame.frame === "hello_ack") {
        this.reducer.set_phase("connected", undefined);
        const cursor = JSON.parse(this.reducer.head_cursor_json());
        ws.send(
          JSON.stringify({
            request_id: "sim-sub",
            op: "subscribe",
            topics: ["chat", "cluster"],
            since: cursor,
            destination: DEST,
          })
        );
        this.emit();
      } else if (frame.frame === "event" && frame.envelope) {
        const env = frame.envelope as { event?: { event?: string } };
        const evName = env.event?.event;
        const changed = this.reducer.apply_event_json(JSON.stringify(frame.envelope));
        if (changed) this.emit();
        if (evName === "runtime_state_loaded" || evName === "runtime_reset") {
          // ANV-09: Discard stale WS subscription & rehydrate cleanly for the active profile.
          if (this.ws === ws) {
            this.ws = null;
          }
          try {
            ws.close();
          } catch {
            // ignore
          }
          void this.connectLive(this.baseUrl, this.bearerToken, this.deviceLabel);
        }
      } else if (frame.frame === "replay_progress") {
        this.reducer.apply_replay_progress(
          BigInt(Number(frame.replayed_count ?? 0)),
          BigInt(Number(frame.total_to_replay ?? 0)),
          BigInt(Number(frame.last_replayed_seq ?? 0))
        );
        this.emit();
      } else if (frame.frame === "replay_complete") {
        const hc = (frame.head_cursor ?? {}) as { term?: number; seq?: number };
        const headTerm = Number(hc.term ?? 0);
        const headSeq = Number(hc.seq ?? 0);
        const lastReplayed = Number(frame.last_replayed_seq ?? headSeq);
        const complete = frame.complete !== false;
        const changed = this.reducer.apply_replay_complete(
          BigInt(headTerm),
          BigInt(headSeq),
          BigInt(lastReplayed),
          complete
        );
        if (changed) this.emit();
        if (!complete || (lastReplayed > 0 && lastReplayed < headSeq)) {
          void this.recoverEventGap(lastReplayed);
        }
      } else if (frame.frame === "response" && frame.ok === false) {
        const errObj = frame.error as { code?: string; message?: string } | undefined;
        if (errObj?.code === "unauthorized") {
          this.reducer.set_phase("auth_failed", errObj.message || "Unauthorized");
          this.emit();
        }
      }
    };

    ws.onclose = () => {
      if (this.ws !== ws || this.mode !== "live" || !this.reducer) return;
      this.ws = null;
      this.reducer.set_phase("reconnecting", "WebSocket closed");
      this.emit();
      this.reconnectTimer = window.setTimeout(() => {
        if (this.mode === "live") {
          void this.connectLive(this.baseUrl, this.bearerToken, this.deviceLabel);
        }
      }, 2000);
    };
  }

  disconnect() {
    this.stopLiveTransport();
    if (!this.reducer) return;
    this.reducer.clear_session();
    this.emit();
  }

  private async recoverEventGap(startAfterSeq: number) {
    if (!this.reducer || this.mode !== "live") return;
    let after = startAfterSeq;
    for (let page = 0; page < 40; page++) {
      try {
        const res = await fetch(`${this.baseUrl}/v1/rpc`, {
          method: "POST",
          headers: this.authHeaders(),
          body: JSON.stringify({
            request_id: `sim-gap-${Math.random().toString(36).slice(2, 8)}`,
            op: "fetch_events_page",
            after_seq: after,
            limit: 500,
            topics: ["chat", "cluster"],
            destination: DEST,
          }),
        });
        if (!res.ok) break;
        const frame = await res.json();
        const data = frame?.payload?.value;
        if (!frame?.ok || !data || !Array.isArray(data.events)) break;
        let anyChanged = false;
        for (const ev of data.events) {
          if (this.reducer.apply_event_json(JSON.stringify(ev))) {
            anyChanged = true;
          }
        }
        if (anyChanged) this.emit();
        const nextAfter = Number(data.last_seq ?? after);
        if (!data.has_more || nextAfter <= after) break;
        after = nextAfter;
      } catch {
        break;
      }
    }
  }

  setDraft(text: string) {
    if (!this.reducer) return;
    this.reducer.set_draft(text);
    this.emit();
  }

  setTargetWorker(label: string | null) {
    if (!this.reducer) return;
    this.reducer.set_selected_worker(label ?? undefined);
    this.emit();
  }

  async sendMessage(content: string) {
    const trimmed = content.trim();
    if (!trimmed || !this.reducer) return;
    const { local_id, idempotency_key } = JSON.parse(this.reducer.begin_optimistic_send(trimmed)) as {
      local_id: string;
      idempotency_key: string;
    };
    const selectedWorker = this.snapshot().selected_worker;
    this.emit();

    if (this.mode !== "live") {
      this.simulateMockSend(local_id, idempotency_key, trimmed, selectedWorker);
      return;
    }

    await this.deliverLiveRpcSend(local_id, idempotency_key, trimmed, selectedWorker);
  }

  async retryFailedMessage(localId: string) {
    if (!this.reducer) return;
    const snap = this.snapshot();
    const targetMsg = snap.messages.find((m) => m.id === localId);
    if (targetMsg && targetMsg.processing_error && targetMsg.seq > 0) {
      this.reducer.mark_processing_retrying(localId);
      this.emit();
      if (this.mode !== "live") return;
      try {
        const res = await fetch(`${this.baseUrl}/v1/rpc`, {
          method: "POST",
          headers: this.authHeaders(),
          body: JSON.stringify({
            request_id: `sim-retry-${Math.random().toString(36).slice(2, 10)}`,
            op: "retry_message_processing",
            message_id: localId,
            destination: DEST,
          }),
        });
        const frame = await res.json().catch(() => ({}));
        if (!res.ok || frame.ok === false) {
          this.reducer.apply_event_json(
            JSON.stringify({
              cursor: { term: 0, seq: 0 },
              origin_node: "local",
              timestamp: new Date().toISOString(),
              topic: "chat",
              destination: DEST,
              event: {
                event: "message_processing_failed",
                message_ids: [localId],
                destination: DEST,
                stage: "categorization",
                error: frame.error?.message || `Retry rejected (HTTP ${res.status})`,
                actionable_hint: "Check daemon LLM provider configuration and try again.",
                retryable: true,
                failed_at: new Date().toISOString(),
              },
            })
          );
          this.emit();
        }
      } catch (err) {
        this.reducer.set_phase(
          "reconnecting",
          err instanceof Error ? err.message : "Network error retrying message"
        );
        this.emit();
      }
      return;
    }

    const raw = this.reducer.prepare_retry(localId);
    if (!raw) return;
    const { local_id, idempotency_key, content } = JSON.parse(raw) as {
      local_id: string;
      idempotency_key: string;
      content: string;
    };
    const selectedWorker = snap.selected_worker;
    this.emit();

    if (this.mode !== "live") {
      this.simulateMockSend(local_id, idempotency_key, content, selectedWorker);
      return;
    }
    await this.deliverLiveRpcSend(local_id, idempotency_key, content, selectedWorker);
  }

  private async deliverLiveRpcSend(
    localId: string,
    idem: string,
    content: string,
    targetWorker: string | null
  ) {
    if (!this.reducer) return;
    try {
      const res = await fetch(`${this.baseUrl}/v1/rpc`, {
        method: "POST",
        headers: this.authHeaders(),
        body: JSON.stringify({
          request_id: `sim-${Math.random().toString(36).slice(2, 10)}`,
          idempotency_key: idem,
          op: "send_message",
          content,
          destination: DEST,
          source_surface: "mobile",
          ...(targetWorker ? { target_worker: targetWorker } : {}),
        }),
      });
      if (res.status === 401) {
        this.reducer.mark_send_failed(localId, "Unauthorized (401)");
        this.reducer.set_phase("auth_failed", "Bearer token rejected");
        this.emit();
        return;
      }
      const frame = await res.json();
      if (frame.ok && frame.payload?.kind === "message_accepted") {
        this.reducer.mark_send_accepted(
          localId,
          idem,
          frame.payload.message_id,
          BigInt(frame.payload.cursor?.term ?? 1),
          BigInt(frame.payload.cursor?.seq ?? 0)
        );
      } else {
        this.reducer.mark_send_failed(localId, frame.error?.message || "Send rejected");
      }
    } catch (err) {
      this.reducer.mark_send_failed(localId, err instanceof Error ? err.message : "Network error");
    }
    this.emit();
  }

  async replyToPending(pendingMessageId: string, choiceText: string) {
    if (!this.reducer) return;
    this.reducer.resolve_pending_local(pendingMessageId);
    this.emit();
    await this.sendMessage(choiceText);

    if (this.mode === "live") {
      try {
        await fetch(`${this.baseUrl}/v1/rpc`, {
          method: "POST",
          headers: this.authHeaders(),
          body: JSON.stringify({
            request_id: `sim-res-${Math.random().toString(36).slice(2, 8)}`,
            op: "resolve_pending_reply",
            message_id: pendingMessageId,
          }),
        });
      } catch {
        // ignore
      }
    }
  }

  async loadOlderMessages() {
    if (!this.reducer || this.mode !== "live") return;
    const oldest = this.reducer.oldest_seq();
    if (oldest === undefined) return;
    this.reducer.set_loading_history(true);
    this.emit();
    try {
      const res = await fetch(
        `${this.baseUrl}/v1/chat/timeline?destination=${encodeURIComponent(DEST)}&before_seq=${oldest}&limit=50`,
        { headers: this.authHeaders() }
      );
      if (res.ok) {
        this.reducer.apply_timeline_page_json(await res.text(), true);
      }
    } finally {
      this.reducer.set_loading_history(false);
      this.emit();
    }
  }

  async refreshStatus() {
    if (!this.reducer || this.mode !== "live") return;
    try {
      const [hRes, cRes, pRes] = await Promise.all([
        fetch(`${this.baseUrl}/v1/health`, { headers: this.authHeaders() }),
        fetch(`${this.baseUrl}/v1/cluster`, { headers: this.authHeaders() }),
        fetch(`${this.baseUrl}/v1/chat/pending?destination=${encodeURIComponent(DEST)}`, {
          headers: this.authHeaders(),
        }),
      ]);
      this.reducer.apply_health_and_cluster_json(
        hRes.ok ? await hRes.text() : undefined,
        cRes.ok ? await cRes.text() : undefined
      );
      if (pRes.ok) {
        const parsed = await pRes.json();
        this.reducer.set_pending_replies_json(JSON.stringify(parsed.items ?? []));
      }
      this.emit();
    } catch {
      // ignore
    }
  }

  /** Inject a simulated live `ChatActivityChanged` event directly through the Rust WASM reducer. */
  injectMockActivity(activity: Record<string, unknown>) {
    if (!this.reducer) return;
    this.reducer.apply_event_json(
      JSON.stringify({
        cursor: { term: 1, seq: this.mockSeq },
        origin_node: "node-wsl",
        timestamp: new Date().toISOString(),
        topic: "chat",
        destination: DEST,
        event: {
          event: "chat_activity_changed",
          destination: DEST,
          project_id: "arch-demo",
          activity,
        },
      })
    );
    this.emit();
  }

  private simulateMockSend(
    localId: string,
    idem: string,
    content: string,
    selectedWorker: string | null
  ) {
    window.setTimeout(() => {
      if (!this.reducer) return;
      this.mockSeq += 1;
      const msgId = `msg-sim-${this.mockSeq}`;
      this.reducer.mark_send_accepted(localId, idem, msgId, BigInt(1), BigInt(this.mockSeq));
      this.injectMockActivity({
        state: "thinking",
        summary: selectedWorker ? `Dispatching to ${selectedWorker}` : "Routing via ubuntu-wsl leader",
      });

      window.setTimeout(() => {
        if (!this.reducer) return;
        this.injectMockActivity({ state: "composing" });
        window.setTimeout(() => {
          if (!this.reducer) return;
          this.mockSeq += 1;
          const host = selectedWorker || "archlinux";
          this.reducer.apply_event_json(
            JSON.stringify({
              cursor: { term: 1, seq: this.mockSeq },
              origin_node: "node-wsl",
              timestamp: new Date().toISOString(),
              topic: "chat",
              destination: DEST,
              event: {
                event: "outbound_delivered",
                delivery_id: `del-${this.mockSeq}`,
                message_id: `msg-out-${this.mockSeq}`,
                history_seq: this.mockSeq,
                destination: DEST,
                project_id: "arch-demo",
                lane: "project",
                content: `Queued your request on **${host}** and started the builder.\n\n- Target host: \`${host}\`\n- Request: ${content}`,
                widgets: [
                  {
                    widget: "queue_receipt",
                    receipt_key: `rcpt-${this.mockSeq}`,
                    project_id: "arch-demo",
                    project_name: "Arch Demo",
                    goal: content.slice(0, 64),
                    understood: `Build and verify on ${host} remote worker`,
                    status: "in_progress",
                    work_item_ids: ["wi-1"],
                    next_step: `Streaming live builder telemetry from ${host} to ubuntu-wsl`,
                    stack_revision: 4,
                    items: [
                      { title: `Init scratch workspace on ${host}`, status: "in_progress" },
                      { title: "Run cargo test verification", status: "queued" },
                    ],
                  },
                ],
                items: [],
                requires_reply: false,
                composed: true,
                fallback_used: false,
              },
            })
          );
          this.emit();
        }, 550);
      }, 650);
    }, 320);
  }

  /** Hydrate deterministic UI iteration presets directly through the Rust WASM reducer. */
  loadScenario(scenario: SimScenarioId) {
    this.stopLiveTransport();
    this.mode = scenario;
    if (!this.reducer) return;
    this.reducer.clear_session();

    if (scenario === "pairing") {
      this.emit();
      return;
    }

    const nowIso = new Date().toISOString();
    const isFollower = scenario === "arch_follower_active";
    const targetUrl = isFollower ? "http://100.88.140.200:4180" : "http://10.0.0.83:4180";
    this.reducer.reset_for_connection(targetUrl, "iPhone 16 Pro");

    const selfNode = isFollower
      ? { node_id: "node-arch", label: "archlinux", created_at: nowIso }
      : { node_id: "node-wsl", label: "ubuntu-wsl", created_at: nowIso };
    const selfPlatform = isFollower
      ? {
          os: "linux",
          arch: "x86_64",
          environment: "archlinux",
          capabilities: ["linux", "archlinux", "rust", "docker"],
        }
      : {
          os: "linux",
          arch: "x86_64",
          environment: "wsl",
          capabilities: ["linux", "wsl", "ubuntu", "rust", "node"],
        };
    const peerNode = isFollower
      ? {
          node_id: "node-wsl",
          label: "ubuntu-wsl",
          advertise_addr: "http://100.88.49.60:4180",
          role: "leader",
          term: 1,
          online: true,
          last_seen_at: nowIso,
          last_applied_seq: 163,
          harnesses: ["agy", "claude", "codex", "pi"],
          platform: {
            os: "linux",
            arch: "x86_64",
            environment: "wsl",
            capabilities: ["linux", "wsl", "ubuntu", "rust", "node"],
          },
        }
      : {
          node_id: "node-arch",
          label: "archlinux",
          advertise_addr: "http://100.88.140.200:4180",
          role: "follower",
          term: 1,
          online: true,
          last_seen_at: nowIso,
          last_applied_seq: 163,
          harnesses: ["agy", "claude", "codex", "pi"],
          platform: {
            os: "linux",
            arch: "x86_64",
            environment: "archlinux",
            capabilities: ["linux", "archlinux", "rust", "docker"],
          },
        };

    const role = isFollower
      ? {
          role: "follower",
          term: 1,
          leader_id: "node-wsl",
          leader_label: "ubuntu-wsl",
          leader_addr: "http://100.88.49.60:4180",
        }
      : { role: "leader", term: 1, elected_at: nowIso };

    this.reducer.apply_health_and_cluster_json(
      JSON.stringify({
        ok: true,
        service: "anvil-agentd",
        protocol_version: 1,
        node: selfNode,
        platform: selfPlatform,
        role,
        head_cursor: { term: 1, seq: 42 },
        llm_configured: true,
        llm_provider: "codex-oauth-responses",
        llm_model: "gpt-6.2-sol",
        mesh_provider: "netbird",
        mesh_online: true,
        mesh_ip: isFollower ? "100.88.140.200" : "100.88.49.60",
      }),
      JSON.stringify({
        self_node: selfNode,
        self_platform: selfPlatform,
        self_harnesses: ["agy", "claude", "codex", "pi"],
        role,
        term: 1,
        leader_id: "node-wsl",
        leader_addr: "http://100.88.49.60:4180",
        failover_policy: "availability",
        head_cursor: { term: 1, seq: 42 },
        mesh: { provider: "netbird", online: true, ip: "100.88.49.60" },
        peers: [peerNode],
      })
    );

    this.reducer.set_selected_worker("archlinux");

    this.reducer.apply_event_json(
      JSON.stringify({
        cursor: { term: 1, seq: 40 },
        origin_node: "node-wsl",
        timestamp: new Date(Date.now() - 120_000).toISOString(),
        topic: "chat",
        destination: DEST,
        event: {
          event: "user_message_accepted",
          message_id: "msg-40",
          history_seq: 40,
          sender: "user",
          destination: DEST,
          content: "Build a lightweight Rust status CLI in arch-demo on archlinux",
          source_surface: "mobile",
        },
      })
    );

    this.reducer.apply_event_json(
      JSON.stringify({
        cursor: { term: 1, seq: 41 },
        origin_node: "node-wsl",
        timestamp: new Date(Date.now() - 60_000).toISOString(),
        topic: "chat",
        destination: DEST,
        event: {
          event: "outbound_delivered",
          delivery_id: "del-41",
          message_id: "msg-41",
          history_seq: 41,
          destination: DEST,
          project_id: "arch-demo",
          lane: "project",
          content:
            "Initialized an isolated scratch git workspace on **archlinux** and dispatched `codex` to build `arch-demo`.\n\nShould we also add JSON output (`--json`) for scripts?",
          widgets: [
            {
              widget: "queue_receipt",
              receipt_key: "rcpt-41",
              project_id: "arch-demo",
              project_name: "Arch Demo",
              goal: "Build lightweight Rust status CLI",
              understood: "Create scratch workspace on archlinux and implement status command",
              status: "in_progress",
              work_item_ids: ["wi-1", "wi-2"],
              next_step: "Run cargo test on archlinux once CLI compiles",
              stack_revision: 2,
              items: [
                { title: "Scaffold Rust CLI & arg parser", status: "in_progress" },
                { title: "Add unit tests & verify exit codes", status: "queued" },
              ],
            },
          ],
          items: [
            {
              id: "it-41",
              source: "project:arch-demo",
              kind: "question",
              title: "Include JSON output flag?",
              project_id: "arch-demo",
              lane: "project",
              requires_reply: true,
              question: "Add `--json` flag to the status CLI?",
              choices: ["Yes, add --json", "Keep text-only"],
            },
          ],
          requires_reply: true,
          composed: true,
          fallback_used: false,
        },
      })
    );

    if (scenario === "arch_follower_active") {
      this.reducer.set_phase("connected", undefined);
      this.injectMockActivity({ state: "thinking", summary: "Inspecting cargo test output on archlinux" });
    } else if (scenario === "failed_send_retry") {
      this.reducer.set_phase("reconnecting", "Temporary mesh drop");
      const { local_id } = JSON.parse(
        this.reducer.begin_optimistic_send("Also wire up --watch mode")
      ) as { local_id: string };
      this.reducer.mark_send_failed(local_id, "Network timeout");
    } else if (scenario === "auth_revoked") {
      this.reducer.set_phase("auth_failed", "Device token was revoked by operator (401)");
    } else {
      this.reducer.set_phase("connected", undefined);
    }

    this.emit();
  }
}
