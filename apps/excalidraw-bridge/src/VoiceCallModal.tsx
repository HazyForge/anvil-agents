import React, { useCallback, useEffect, useRef, useState } from "react";
import { bridgeApi } from "./client";
import type {
  VoiceAutoCallPolicyDto,
  VoiceBriefingAgendaDto,
  VoiceCallRecordDto,
  VoiceConfigDto,
  VoiceConfigUpdateDto,
  VoiceProviderKind,
  VoiceRoutedActionDto,
  VoiceSessionBootstrapDto,
  VoiceTranscriptTurnDto,
} from "./types";

interface VoiceCallModalProps {
  open: boolean;
  onClose: () => void;
  onInboxChanged: () => void;
  onNotify: (msg: string, isError?: boolean) => void;
}

const PROVIDER_LABELS: Record<VoiceProviderKind, string> = {
  eleven_labs: "ElevenLabs",
  openai_realtime: "OpenAI Realtime",
  gemini_live: "Gemini Live",
};

function fmtTime(iso: string): string {
  try {
    return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  } catch {
    return iso;
  }
}

export const VoiceCallModal: React.FC<VoiceCallModalProps> = ({
  open,
  onClose,
  onInboxChanged,
  onNotify,
}) => {
  const [tab, setTab] = useState<"live" | "history" | "settings">("live");
  const [config, setConfig] = useState<VoiceConfigDto | null>(null);
  const [agenda, setAgenda] = useState<VoiceBriefingAgendaDto | null>(null);
  const [calls, setCalls] = useState<VoiceCallRecordDto[]>([]);
  const [loading, setLoading] = useState(false);

  const [session, setSession] = useState<VoiceSessionBootstrapDto | null>(null);
  const [connectionState, setConnectionState] = useState<"idle" | "connecting" | "live" | "simulator">("idle");
  const [selectedProvider, setSelectedProvider] = useState<VoiceProviderKind>("eleven_labs");
  const [busyCall, setBusyCall] = useState(false);
  const [busyTurn, setBusyTurn] = useState(false);
  const [utterance, setUtterance] = useState("");
  const [transcript, setTranscript] = useState<VoiceTranscriptTurnDto[]>([]);
  const [actions, setActions] = useState<VoiceRoutedActionDto[]>([]);
  const [clarifications, setClarifications] = useState<Array<Record<string, unknown>>>([]);
  const [lastWarning, setLastWarning] = useState<string | null>(null);

  // Settings form state (never holds stored secrets back from backend)
  const [cfgDraft, setCfgDraft] = useState<VoiceConfigUpdateDto>({});
  const [policyDraft, setPolicyDraft] = useState<VoiceAutoCallPolicyDto | null>(null);
  const [savingCfg, setSavingCfg] = useState(false);

  const pcRef = useRef<RTCPeerConnection | null>(null);
  const dcRef = useRef<RTCDataChannel | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const mediaStreamRef = useRef<MediaStream | null>(null);
  const audioElRef = useRef<HTMLAudioElement | null>(null);

  const teardownMedia = useCallback(() => {
    if (dcRef.current) {
      try {
        dcRef.current.close();
      } catch {
        // ignore
      }
      dcRef.current = null;
    }
    if (pcRef.current) {
      try {
        pcRef.current.close();
      } catch {
        // ignore
      }
      pcRef.current = null;
    }
    if (wsRef.current) {
      try {
        wsRef.current.close();
      } catch {
        // ignore
      }
      wsRef.current = null;
    }
    if (mediaStreamRef.current) {
      for (const track of mediaStreamRef.current.getTracks()) {
        track.stop();
      }
      mediaStreamRef.current = null;
    }
    if (audioElRef.current) {
      audioElRef.current.srcObject = null;
    }
  }, []);

  const loadAll = useCallback(async () => {
    setLoading(true);
    try {
      const [cfgRes, agRes, callsRes] = await Promise.all([
        bridgeApi.getVoiceConfig(),
        bridgeApi.getVoiceAgenda(),
        bridgeApi.listVoiceCalls(25),
      ]);
      setConfig(cfgRes.config);
      setSelectedProvider(cfgRes.config.provider);
      setPolicyDraft(cfgRes.config.auto_call_policy);
      setAgenda(agRes.agenda);
      setCalls(callsRes.calls);
    } catch (err) {
      onNotify(`Failed loading voice state: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setLoading(false);
    }
  }, [onNotify]);

  useEffect(() => {
    if (open) {
      void loadAll();
    } else {
      teardownMedia();
    }
    return () => {
      teardownMedia();
    };
  }, [open, loadAll, teardownMedia]);

  const executeSessionTool = useCallback(
    async (callId: string, toolName: string, args: Record<string, unknown>) => {
      const res = await bridgeApi.executeVoiceTool(callId, toolName, args);
      const r = res.result;
      if (r.actions_recorded.length > 0) {
        setActions((prev) => [...prev, ...r.actions_recorded]);
      }
      if (r.needs_clarification.length > 0) {
        setClarifications((prev) => [...prev, ...r.needs_clarification]);
      }
      if (toolName === "clear_inbox_items" || toolName === "answer_question_card") {
        onInboxChanged();
        void bridgeApi.getVoiceAgenda().then((ag) => setAgenda(ag.agenda)).catch(() => {});
      }
      if (r.spoken_hint) {
        setTranscript((prev) => [
          ...prev,
          {
            role: "assistant",
            text: r.spoken_hint!,
            timestamp: new Date().toISOString(),
            routed_summary: toolName,
          },
        ]);
      }
      return r;
    },
    [onInboxChanged]
  );

  const connectOpenAiWebRtc = useCallback(
    async (boot: VoiceSessionBootstrapDto) => {
      if (!boot.ephemeral_token) {
        setConnectionState("simulator");
        return;
      }
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      mediaStreamRef.current = stream;
      const pc = new RTCPeerConnection();
      pcRef.current = pc;
      for (const track of stream.getTracks()) {
        pc.addTrack(track, stream);
      }
      pc.ontrack = (ev) => {
        if (audioElRef.current) {
          audioElRef.current.srcObject = ev.streams[0];
        }
      };

      const dc = pc.createDataChannel("oai-events");
      dcRef.current = dc;
      dc.onopen = () => {
        setConnectionState("live");
        dc.send(
          JSON.stringify({
            type: "session.update",
            session: {
              instructions: boot.agenda.system_instructions,
              tools: boot.tool_schemas,
            },
          })
        );
      };
      dc.onmessage = async (ev) => {
        try {
          const msg = JSON.parse(String(ev.data)) as Record<string, unknown>;
          if (msg.type === "response.function_call_arguments.done") {
            const name = String(msg.name ?? "");
            const callId = String(msg.call_id ?? "");
            const rawArgs = typeof msg.arguments === "string" ? JSON.parse(msg.arguments) : {};
            const toolOut = await executeSessionTool(boot.call_id, name, rawArgs as Record<string, unknown>);
            dc.send(
              JSON.stringify({
                type: "conversation.item.create",
                item: {
                  type: "function_call_output",
                  call_id: callId,
                  output: JSON.stringify(toolOut),
                },
              })
            );
            dc.send(JSON.stringify({ type: "response.create" }));
          } else if (msg.type === "conversation.item.input_audio_transcription.completed") {
            const txt = String(msg.transcript ?? "").trim();
            if (txt) {
              setTranscript((prev) => [
                ...prev,
                { role: "user", text: txt, timestamp: new Date().toISOString() },
              ]);
            }
          }
        } catch {
          // ignore malformed event frames
        }
      };

      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      const endpoint = boot.session_url || "https://api.openai.com/v1/realtime/calls";
      const sdpResp = await fetch(endpoint, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${boot.ephemeral_token}`,
          "Content-Type": "application/sdp",
        },
        body: offer.sdp,
      });
      if (!sdpResp.ok) {
        throw new Error(`OpenAI Realtime WebRTC HTTP ${sdpResp.status}`);
      }
      const answerSdp = await sdpResp.text();
      await pc.setRemoteDescription({ type: "answer", sdp: answerSdp });
    },
    [executeSessionTool]
  );

  const connectWebSocketProvider = useCallback(
    async (boot: VoiceSessionBootstrapDto) => {
      if (!boot.session_url) {
        setConnectionState("simulator");
        return;
      }
      const ws = new WebSocket(boot.session_url);
      wsRef.current = ws;
      ws.onopen = () => {
        setConnectionState("live");
        if (boot.provider === "eleven_labs") {
          ws.send(
            JSON.stringify({
              type: "conversation_initiation_client_data",
              conversation_config_override: {
                agent: { prompt: { prompt: boot.agenda.system_instructions } },
              },
              dynamic_variables: {
                anvil_call_id: boot.call_id,
                anvil_decision_count: boot.agenda.spoken_items.length,
              },
            })
          );
        } else if (boot.provider === "gemini_live") {
          ws.send(
            JSON.stringify({
              setup: {
                model: boot.model || "models/gemini-2.5-flash-native-audio-preview",
                systemInstruction: {
                  parts: [{ text: boot.agenda.system_instructions }],
                },
                tools: [{ functionDeclarations: boot.tool_schemas }],
              },
            })
          );
        }
      };
      ws.onmessage = async (ev) => {
        try {
          const msg = JSON.parse(String(ev.data)) as Record<string, unknown>;
          // ElevenLabs client tool call
          if (msg.type === "client_tool_call" && msg.client_tool_call) {
            const ctc = msg.client_tool_call as Record<string, unknown>;
            const name = String(ctc.tool_name ?? "");
            const tcId = String(ctc.tool_call_id ?? "");
            const params = (ctc.parameters ?? {}) as Record<string, unknown>;
            const out = await executeSessionTool(boot.call_id, name, params);
            ws.send(
              JSON.stringify({
                type: "client_tool_result",
                tool_call_id: tcId,
                result: JSON.stringify(out),
                is_error: !out.ok,
              })
            );
          } else if (msg.type === "user_transcript" && msg.user_transcription_event) {
            const txt = String(
              (msg.user_transcription_event as Record<string, unknown>).user_transcript ?? ""
            ).trim();
            if (txt) {
              setTranscript((prev) => [
                ...prev,
                { role: "user", text: txt, timestamp: new Date().toISOString() },
              ]);
            }
          } else if (msg.toolCall && (msg.toolCall as Record<string, unknown>).functionCalls) {
            // Gemini Live tool call
            const fcs = (msg.toolCall as Record<string, unknown>).functionCalls as Array<
              Record<string, unknown>
            >;
            const responses = [];
            for (const fc of fcs) {
              const out = await executeSessionTool(
                boot.call_id,
                String(fc.name ?? ""),
                (fc.args ?? {}) as Record<string, unknown>
              );
              responses.push({
                id: fc.id,
                name: fc.name,
                response: out,
              });
            }
            ws.send(JSON.stringify({ toolResponse: { functionResponses: responses } }));
          }
        } catch {
          // ignore non-JSON audio/control frames
        }
      };
      ws.onerror = () => {
        setLastWarning("Provider WebSocket disconnected; interactive companion turn bar remains active.");
        setConnectionState("simulator");
      };
      ws.onclose = () => {
        setConnectionState((cur) => (cur === "live" ? "simulator" : cur));
      };
    },
    [executeSessionTool]
  );

  const handleStartCall = async () => {
    setBusyCall(true);
    setLastWarning(null);
    setTranscript([]);
    setActions([]);
    setClarifications([]);
    try {
      const res = await bridgeApi.startVoiceSession({
        entity_id: "inbox_steward",
        provider: selectedProvider,
        channel: "web",
        trigger_reason: "studio_inbox",
      });
      const boot = res.session;
      setSession(boot);
      setAgenda(boot.agenda);
      if (boot.provider_warning) {
        setLastWarning(boot.provider_warning);
      }
      if (boot.transport === "webrtc") {
        setConnectionState("connecting");
        try {
          await connectOpenAiWebRtc(boot);
        } catch (err) {
          teardownMedia();
          setLastWarning(
            `WebRTC handshake fell back to companion mode: ${err instanceof Error ? err.message : String(err)}`
          );
          setConnectionState("simulator");
        }
      } else if (boot.transport === "websocket") {
        setConnectionState("connecting");
        await connectWebSocketProvider(boot);
      } else {
        setConnectionState("simulator");
      }
    } catch (err) {
      onNotify(`Could not start voice call: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setBusyCall(false);
    }
  };

  const handleEndCall = async () => {
    if (!session) return;
    setBusyCall(true);
    teardownMedia();
    try {
      const res = await bridgeApi.endVoiceSession(
        session.call_id,
        `Studio voice briefing (${transcript.length} turn(s), ${actions.length} action(s))`
      );
      const qCount = res.call.pending_clarifications.length;
      setSession(null);
      setConnectionState("idle");
      onNotify(
        qCount > 0
          ? `Call ended — ${qCount} clarification${qCount === 1 ? "" : "s"} queued back into Execution Inbox.`
          : "Call ended cleanly."
      );
      onInboxChanged();
      void loadAll();
    } catch (err) {
      onNotify(`Failed ending call: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setBusyCall(false);
    }
  };

  const handlePlacePhoneCall = async () => {
    if (!config?.operator_phone_number) {
      setTab("settings");
      onNotify("Set your operator phone number in Voice Settings first.", true);
      return;
    }
    setBusyCall(true);
    try {
      const res = await bridgeApi.placeOutboundVoiceCall({
        entity_id: "inbox_steward",
        provider: selectedProvider,
        trigger_reason: "studio_dial_out",
      });
      onNotify(res.call.summary || `Dialing ${config.operator_phone_number}…`);
      void loadAll();
    } catch (err) {
      onNotify(`Outbound call failed: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setBusyCall(false);
    }
  };

  const handleSendUtterance = async () => {
    const txt = utterance.trim();
    if (!txt || busyTurn) return;
    setBusyTurn(true);
    try {
      let activeCallId = session?.call_id;
      if (!activeCallId) {
        const started = await bridgeApi.startVoiceSession({
          entity_id: "inbox_steward",
          provider: selectedProvider,
          channel: "web",
          trigger_reason: "studio_companion_turn",
        });
        activeCallId = started.session.call_id;
        setSession(started.session);
        setConnectionState("simulator");
        if (started.session.provider_warning) {
          setLastWarning(started.session.provider_warning);
        }
      }
      setTranscript((prev) => [
        ...prev,
        { role: "user", text: txt, timestamp: new Date().toISOString() },
      ]);
      setUtterance("");
      await executeSessionTool(activeCallId, "route_voice_utterance", {
        transcript: txt,
        referenced_agenda_ids: agenda?.spoken_items.slice(0, 5).map((i) => i.entry_id) ?? [],
      });
    } catch (err) {
      onNotify(`Routing failed: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setBusyTurn(false);
    }
  };

  const handleClearAllFyi = async () => {
    if (!agenda || agenda.suppressed_fyi_total === 0) return;
    setBusyTurn(true);
    try {
      let activeCallId = session?.call_id;
      if (!activeCallId) {
        const started = await bridgeApi.startVoiceSession({
          entity_id: "inbox_steward",
          provider: selectedProvider,
          channel: "web",
          trigger_reason: "clear_fyi",
        });
        activeCallId = started.session.call_id;
        setSession(started.session);
        setConnectionState("simulator");
      }
      await executeSessionTool(activeCallId, "clear_inbox_items", { clear_all_fyi: true });
      onNotify(`Cleared ${agenda.suppressed_fyi_total} routine FYI item(s).`);
    } catch (err) {
      onNotify(`Failed clearing FYI: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setBusyTurn(false);
    }
  };

  const handleSaveConfig = async () => {
    if (!policyDraft) return;
    setSavingCfg(true);
    try {
      const payload: VoiceConfigUpdateDto = {
        ...cfgDraft,
        auto_call_policy: policyDraft,
      };
      const res = await bridgeApi.updateVoiceConfig(payload);
      setConfig(res.config);
      setSelectedProvider(res.config.provider);
      setPolicyDraft(res.config.auto_call_policy);
      setCfgDraft({});
      onNotify("Voice settings saved.");
      void bridgeApi.getVoiceAgenda().then((ag) => setAgenda(ag.agenda)).catch(() => {});
    } catch (err) {
      onNotify(`Save failed: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setSavingCfg(false);
    }
  };

  if (!open) return null;

  return (
    <div
      className="diff-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Talk Through Inbox"
      onClick={onClose}
    >
      <div
        className="diff-modal-card profiles-modal-card"
        style={{ width: "min(980px, 94vw)", maxHeight: "88vh", display: "flex", flexDirection: "column" }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="diff-modal-header">
          <div className="diff-modal-title-group" style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
            <h3 style={{ margin: 0 }}>Talk Through Inbox</h3>
            <span className="wb-pill-steward">inbox_steward · {PROVIDER_LABELS[selectedProvider]}</span>
            <span className={connectionState === "live" ? "wb-pill-ok" : "wb-pill-muted"}>
              {connectionState === "live"
                ? "Live audio"
                : connectionState === "connecting"
                  ? "Connecting…"
                  : connectionState === "simulator"
                    ? "Companion / Simulator"
                    : "Idle"}
            </span>
          </div>
          <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
            <div className="wb-mode-toggle" role="tablist">
              <button
                type="button"
                role="tab"
                aria-selected={tab === "live"}
                className={tab === "live" ? "active" : ""}
                onClick={() => setTab("live")}
              >
                Live Briefing
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={tab === "history"}
                className={tab === "history" ? "active" : ""}
                onClick={() => setTab("history")}
              >
                Call History ({calls.length})
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={tab === "settings"}
                className={tab === "settings" ? "active" : ""}
                onClick={() => setTab("settings")}
              >
                Settings
              </button>
            </div>
            <button type="button" className="btn-ghost-xs" onClick={onClose}>
              ✕ Close
            </button>
          </div>
        </div>

        <audio ref={audioElRef} autoPlay style={{ display: "none" }} />

        {lastWarning && (
          <div className="profiles-modal-warn" style={{ margin: "8px 16px 0" }}>
            {lastWarning}
          </div>
        )}

        <div style={{ padding: 16, overflowY: "auto", flex: 1 }}>
          {tab === "live" && (
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1.25fr", gap: 16, alignItems: "start" }}>
              {/* Left column: Spoken Decisions Agenda vs Suppressed Routine FYI */}
              <div style={{ display: "grid", gap: 12 }}>
                <div style={{ border: "1px solid #e2e8f0", borderRadius: 10, padding: 12, background: "#fff" }}>
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 8 }}>
                    <strong style={{ fontSize: 13 }}>
                      Spoken Agenda ({agenda?.spoken_items.length ?? 0})
                    </strong>
                    {agenda?.should_auto_call && (
                      <span className="wb-pill-danger" title={agenda.auto_call_reason || ""}>
                        Call-worthy
                      </span>
                    )}
                  </div>
                  {loading && !agenda ? (
                    <div className="wb-meta-xs">Loading agenda…</div>
                  ) : !agenda || agenda.spoken_items.length === 0 ? (
                    <div className="wb-meta-xs">
                      No decisions, blockers, or voice clarifications pending. Routine FYI stays quiet.
                    </div>
                  ) : (
                    <ol style={{ margin: 0, paddingLeft: 18, display: "grid", gap: 8 }}>
                      {agenda.spoken_items.map((item) => (
                        <li key={item.entry_id} style={{ fontSize: 12.5 }}>
                          <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                            {item.is_voice_clarification && (
                              <span className="wb-pill-danger">Clarify</span>
                            )}
                            {item.project_id && (
                              <span className="wb-pill-blue">{item.project_id}</span>
                            )}
                            <strong>{item.title}</strong>
                          </div>
                          <div className="wb-meta-xs" style={{ marginTop: 2 }}>
                            {item.question_summary}
                          </div>
                          {item.origin_voice_excerpt && (
                            <div className="wb-meta-xs" style={{ fontStyle: "italic", marginTop: 2 }}>
                              Prior call: “{item.origin_voice_excerpt}”
                            </div>
                          )}
                        </li>
                      ))}
                    </ol>
                  )}
                </div>

                <div style={{ border: "1px solid #e2e8f0", borderRadius: 10, padding: 12, background: "#f8fafc" }}>
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8 }}>
                    <div>
                      <strong style={{ fontSize: 13 }}>
                        Suppressed Routine FYI ({agenda?.suppressed_fyi_total ?? 0})
                      </strong>
                      <div className="wb-meta-xs">
                        Stays visible in Inbox; never triggers calls or spoken chatter.
                      </div>
                    </div>
                    {(agenda?.suppressed_fyi_total ?? 0) > 0 && (
                      <button
                        type="button"
                        className="btn-secondary-sm"
                        disabled={busyTurn}
                        onClick={() => void handleClearAllFyi()}
                      >
                        Clear all FYI
                      </button>
                    )}
                  </div>
                  {(agenda?.suppressed_fyi_groups.length ?? 0) > 0 && (
                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginTop: 8 }}>
                      {agenda!.suppressed_fyi_groups.map((g) => (
                        <span key={g.project_id} className="wb-pill-muted">
                          {g.project_id}: {g.count}
                        </span>
                      ))}
                    </div>
                  )}
                </div>
              </div>

              {/* Right column: Call Controls, Multi-subject Router & Transcript */}
              <div style={{ display: "grid", gap: 12 }}>
                <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                  <select
                    className="wb-input"
                    style={{ width: "auto" }}
                    value={selectedProvider}
                    disabled={Boolean(session)}
                    onChange={(e) => setSelectedProvider(e.target.value as VoiceProviderKind)}
                  >
                    <option value="eleven_labs">ElevenLabs Conversational AI</option>
                    <option value="openai_realtime">OpenAI Realtime (gpt-realtime-2.1)</option>
                    <option value="gemini_live">Gemini Live</option>
                  </select>
                  {!session ? (
                    <>
                      <button
                        type="button"
                        className="btn-primary-sm"
                        disabled={busyCall}
                        onClick={() => void handleStartCall()}
                      >
                        {busyCall ? "Starting…" : "🎙 Start Call"}
                      </button>
                      <button
                        type="button"
                        className="btn-secondary-sm"
                        disabled={busyCall}
                        onClick={() => void handlePlacePhoneCall()}
                      >
                        📞 Dial My Phone
                      </button>
                    </>
                  ) : (
                    <button
                      type="button"
                      className="btn-primary-sm"
                      style={{ background: "#dc2626", borderColor: "#dc2626" }}
                      disabled={busyCall}
                      onClick={() => void handleEndCall()}
                    >
                      {busyCall ? "Ending…" : "End Call & Queue Clarifications"}
                    </button>
                  )}
                </div>

                {actions.length > 0 && (
                  <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                    {actions.map((a, idx) => (
                      <span key={`${a.target}-${idx}`} className="wb-pill-ok" title={a.summary}>
                        ✓ {a.target}: {a.kind}
                      </span>
                    ))}
                  </div>
                )}

                {clarifications.length > 0 && (
                  <div className="profiles-modal-warn">
                    {clarifications.length} unclear clause{clarifications.length === 1 ? "" : "s"} will be
                    queued into Execution Inbox when this call ends.
                  </div>
                )}

                <div
                  style={{
                    border: "1px solid #e2e8f0",
                    borderRadius: 10,
                    padding: 12,
                    minHeight: 220,
                    maxHeight: 320,
                    overflowY: "auto",
                    background: "#fff",
                    display: "grid",
                    gap: 8,
                    alignContent: "start",
                  }}
                >
                  {transcript.length === 0 ? (
                    <div className="wb-meta-xs">
                      Start a live call or speak/type a multi-subject directive below. Clear decisions route straight
                      to Project Managers via Anvil Categorizer; unclear bits queue for the next call.
                    </div>
                  ) : (
                    transcript.map((t, i) => (
                      <div
                        key={`${t.timestamp}-${i}`}
                        style={{
                          padding: "8px 10px",
                          borderRadius: 8,
                          background: t.role === "user" ? "#eff6ff" : "#f8fafc",
                          fontSize: 12.5,
                        }}
                      >
                        <div className="wb-meta-xs" style={{ marginBottom: 2 }}>
                          <strong>{t.role === "user" ? "You" : "Steward"}</strong> · {fmtTime(t.timestamp)}
                          {t.routed_summary ? ` · ${t.routed_summary}` : ""}
                        </div>
                        <div>{t.text}</div>
                      </div>
                    ))
                  )}
                </div>

                <div style={{ display: "flex", gap: 8 }}>
                  <input
                    type="text"
                    className="wb-input"
                    style={{ flex: 1 }}
                    value={utterance}
                    disabled={busyTurn}
                    onChange={(e) => setUtterance(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        void handleSendUtterance();
                      }
                    }}
                    placeholder="Say multiple decisions at once (e.g. 'For wishlist use Opus 5.6; uncap world-economy UK tenders')…"
                  />
                  <button
                    type="button"
                    className="btn-primary-sm"
                    disabled={busyTurn || !utterance.trim()}
                    onClick={() => void handleSendUtterance()}
                  >
                    {busyTurn ? "Routing…" : "Route Turn"}
                  </button>
                </div>
              </div>
            </div>
          )}

          {tab === "history" && (
            <div style={{ display: "grid", gap: 10 }}>
              {calls.length === 0 ? (
                <div className="wb-meta-xs">No voice calls recorded yet. Call history stays separate from local_chat.</div>
              ) : (
                calls.map((c) => (
                  <div
                    key={c.call_id}
                    style={{ border: "1px solid #e2e8f0", borderRadius: 10, padding: 12, background: "#fff" }}
                  >
                    <div style={{ display: "flex", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
                      <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                        <strong>{PROVIDER_LABELS[c.provider]}</strong>
                        <span className="wb-pill-muted">{c.channel}</span>
                        <span className={c.status === "completed" ? "wb-pill-ok" : "wb-pill-blue"}>
                          {c.status}
                        </span>
                        <span className="wb-meta-xs">{fmtTime(c.started_at)}</span>
                      </div>
                      <span className="wb-meta-xs">
                        {c.transcript.length} turn(s) · {c.actions.length} action(s) ·{" "}
                        {c.pending_clarifications.length} clarification(s)
                      </span>
                    </div>
                    {c.summary && <div className="wb-meta-xs" style={{ marginTop: 4 }}>{c.summary}</div>}
                    {c.error && <div className="wb-pill-danger" style={{ marginTop: 6 }}>{c.error}</div>}
                    {c.actions.length > 0 && (
                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginTop: 6 }}>
                        {c.actions.map((a, idx) => (
                          <span key={idx} className="wb-pill-ok">
                            {a.target}: {a.summary}
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                ))
              )}
            </div>
          )}

          {tab === "settings" && config && policyDraft && (
            <div style={{ display: "grid", gap: 14, maxWidth: 680 }}>
              <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>Default Provider</span>
                  <select
                    className="wb-input"
                    value={cfgDraft.provider ?? config.provider}
                    onChange={(e) =>
                      setCfgDraft((p) => ({ ...p, provider: e.target.value as VoiceProviderKind }))
                    }
                  >
                    <option value="eleven_labs">ElevenLabs Conversational AI</option>
                    <option value="openai_realtime">OpenAI Realtime (gpt-realtime-2.1)</option>
                    <option value="gemini_live">Gemini Live</option>
                  </select>
                </label>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>Operator Phone (E.164)</span>
                  <input
                    className="wb-input"
                    placeholder="+15551234567"
                    value={cfgDraft.operator_phone_number ?? config.operator_phone_number ?? ""}
                    onChange={(e) =>
                      setCfgDraft((p) => ({ ...p, operator_phone_number: e.target.value }))
                    }
                  />
                </label>
              </div>

              <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                <span className={config.elevenlabs_api_key_configured ? "wb-pill-ok" : "wb-pill-muted"}>
                  ElevenLabs Key: {config.elevenlabs_api_key_configured ? "Configured" : "Not set"}
                </span>
                <span className={config.openai_api_key_configured ? "wb-pill-ok" : "wb-pill-muted"}>
                  OpenAI Key: {config.openai_api_key_configured ? "Configured" : "Not set"}
                </span>
                <span className={config.gemini_api_key_configured ? "wb-pill-ok" : "wb-pill-muted"}>
                  Gemini Key: {config.gemini_api_key_configured ? "Configured" : "Not set"}
                </span>
                <span className={config.twilio_configured ? "wb-pill-ok" : "wb-pill-muted"}>
                  Twilio: {config.twilio_configured ? "Configured" : "Not set"}
                </span>
              </div>

              <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>ElevenLabs Agent ID</span>
                  <input
                    className="wb-input"
                    value={cfgDraft.elevenlabs_agent_id ?? config.elevenlabs_agent_id ?? ""}
                    onChange={(e) => setCfgDraft((p) => ({ ...p, elevenlabs_agent_id: e.target.value }))}
                  />
                </label>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>ElevenLabs Phone Number ID</span>
                  <input
                    className="wb-input"
                    value={cfgDraft.elevenlabs_phone_number_id ?? config.elevenlabs_phone_number_id ?? ""}
                    onChange={(e) =>
                      setCfgDraft((p) => ({ ...p, elevenlabs_phone_number_id: e.target.value }))
                    }
                  />
                </label>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>Set ElevenLabs API Key (write-only)</span>
                  <input
                    type="password"
                    className="wb-input"
                    autoComplete="off"
                    placeholder="Leave blank to keep existing"
                    value={cfgDraft.elevenlabs_api_key ?? ""}
                    onChange={(e) => setCfgDraft((p) => ({ ...p, elevenlabs_api_key: e.target.value }))}
                  />
                </label>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>Set OpenAI API Key (write-only)</span>
                  <input
                    type="password"
                    className="wb-input"
                    autoComplete="off"
                    placeholder="Leave blank to keep existing"
                    value={cfgDraft.openai_api_key ?? ""}
                    onChange={(e) => setCfgDraft((p) => ({ ...p, openai_api_key: e.target.value }))}
                  />
                </label>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>Set Gemini API Key (write-only)</span>
                  <input
                    type="password"
                    className="wb-input"
                    autoComplete="off"
                    placeholder="Leave blank to keep existing"
                    value={cfgDraft.gemini_api_key ?? ""}
                    onChange={(e) => setCfgDraft((p) => ({ ...p, gemini_api_key: e.target.value }))}
                  />
                </label>
                <label style={{ display: "grid", gap: 4, fontSize: 12.5 }}>
                  <span>Webhook Secret (HMAC, write-only)</span>
                  <input
                    type="password"
                    className="wb-input"
                    autoComplete="off"
                    placeholder="Leave blank to keep existing"
                    value={cfgDraft.webhook_secret ?? ""}
                    onChange={(e) => setCfgDraft((p) => ({ ...p, webhook_secret: e.target.value }))}
                  />
                </label>
              </div>

              <div style={{ borderTop: "1px solid #e2e8f0", paddingTop: 12, display: "grid", gap: 8 }}>
                <strong style={{ fontSize: 13 }}>Proactive Auto-Call Policy</strong>
                <label style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 12.5 }}>
                  <input
                    type="checkbox"
                    checked={policyDraft.suppress_routine_fyi}
                    onChange={(e) =>
                      setPolicyDraft({ ...policyDraft, suppress_routine_fyi: e.target.checked })
                    }
                  />
                  Suppress routine FYI completions from calls (keep them quietly in Inbox)
                </label>
                <label style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 12.5 }}>
                  <input
                    type="checkbox"
                    checked={policyDraft.enabled}
                    onChange={(e) => setPolicyDraft({ ...policyDraft, enabled: e.target.checked })}
                  />
                  Enable automatic Steward calling
                </label>
                <label style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 12.5 }}>
                  <input
                    type="checkbox"
                    checked={policyDraft.call_on_blocked_work}
                    onChange={(e) =>
                      setPolicyDraft({ ...policyDraft, call_on_blocked_work: e.target.checked })
                    }
                  />
                  Call immediately on blocked / paused work
                </label>
                <label style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 12.5 }}>
                  <input
                    type="checkbox"
                    checked={policyDraft.call_on_voice_clarification}
                    onChange={(e) =>
                      setPolicyDraft({ ...policyDraft, call_on_voice_clarification: e.target.checked })
                    }
                  />
                  Call back on unresolved voice clarifications
                </label>
                <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr 1fr 1fr", gap: 8 }}>
                  <label style={{ display: "grid", gap: 4, fontSize: 12 }}>
                    <span>Decision backlog</span>
                    <input
                      type="number"
                      min={1}
                      max={50}
                      className="wb-input"
                      value={policyDraft.call_on_decision_backlog}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          call_on_decision_backlog: Number(e.target.value) || 3,
                        })
                      }
                    />
                  </label>
                  <label style={{ display: "grid", gap: 4, fontSize: 12 }}>
                    <span>Cooldown (min)</span>
                    <input
                      type="number"
                      min={1}
                      max={1440}
                      className="wb-input"
                      value={policyDraft.min_call_cooldown_mins}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          min_call_cooldown_mins: Number(e.target.value) || 30,
                        })
                      }
                    />
                  </label>
                  <label style={{ display: "grid", gap: 4, fontSize: 12 }}>
                    <span>Quiet start (UTC)</span>
                    <input
                      type="number"
                      min={0}
                      max={23}
                      className="wb-input"
                      placeholder="None"
                      value={policyDraft.quiet_hours_start_utc ?? ""}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          quiet_hours_start_utc: e.target.value === "" ? null : Number(e.target.value),
                        })
                      }
                    />
                  </label>
                  <label style={{ display: "grid", gap: 4, fontSize: 12 }}>
                    <span>Quiet end (UTC)</span>
                    <input
                      type="number"
                      min={0}
                      max={23}
                      className="wb-input"
                      placeholder="None"
                      value={policyDraft.quiet_hours_end_utc ?? ""}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          quiet_hours_end_utc: e.target.value === "" ? null : Number(e.target.value),
                        })
                      }
                    />
                  </label>
                </div>
              </div>

              <div>
                <button
                  type="button"
                  className="btn-primary-sm"
                  disabled={savingCfg}
                  onClick={() => void handleSaveConfig()}
                >
                  {savingCfg ? "Saving…" : "Save Voice Settings"}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
