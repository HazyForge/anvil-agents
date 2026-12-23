/** Canonical model & harness catalog helpers driven by `/api/catalog` with clean offline fallbacks. */

export interface ModelPresetOption {
  label: string;
  model: string;
}

export interface CatalogMasterPreset {
  id: string;
  label: string;
  spec: string;
  master_harness?: string;
  subordinate_harness?: string;
  description?: string;
}

export interface CatalogModelEntry {
  model_id: string;
  provider_pool?: string;
  harness?: string;
  intelligence_tier?: string;
  best_for?: string[];
  avoid_for?: string[];
}

export interface ModelCatalogSnapshot {
  default_codex_model?: string;
  default_agy_model?: string;
  master_presets?: CatalogMasterPreset[];
  models?: CatalogModelEntry[];
}

export const FALLBACK_BUILDER_DEFAULT_MODEL_BY_HARNESS: Record<string, string> = {
  pi: "google-ai-ultra/gemini-4-neon",
  codex: "gpt-6.3-astra",
  claude: "claude-opus-5-6",
  agy: "gemini-4-neon-high",
  master: "agy:gemini-4-neon-high -> codex:gpt-6.3-astra",
};

export const FALLBACK_BUILDER_MODEL_PRESETS: Record<string, ModelPresetOption[]> = {
  pi: [
    { label: "Gemini 4 Neon (Ultra)", model: "google-ai-ultra/gemini-4-neon" },
    { label: "Gemini 4 Hydrogen (Ultra)", model: "google-ai-ultra/gemini-4-hydrogen" },
    { label: "Gemini 4 Carbon (Ultra)", model: "google-ai-ultra/gemini-4-carbon" },
    { label: "Gemini 3.5 Flash-Lite", model: "google-ai-ultra/gemini-3.5-flash-lite" },
    { label: "GPT-6.3 Astra", model: "openai-codex/gpt-6.3-astra" },
    { label: "DeepSeek V4 Flash", model: "deepseek/deepseek-v4-flash" },
  ],
  agy: [
    { label: "Neon High", model: "gemini-4-neon-high" },
    { label: "Neon XHigh", model: "gemini-4-neon-xhigh" },
    { label: "Hydrogen High", model: "gemini-4-hydrogen-high" },
    { label: "Hydrogen Low (Search)", model: "gemini-4-hydrogen-low" },
    { label: "Carbon High", model: "gemini-4-carbon-high" },
    { label: "Claude Opus 5.6 (3P)", model: "claude-opus-5-6-high" },
    { label: "Claude Sonnet 5.5 (3P)", model: "claude-sonnet-5-5-high" },
    { label: "Claude Sonnet 5.5 Low (3P Search)", model: "claude-sonnet-5-5-low" },
  ],
  claude: [
    { label: "Claude Opus 5.6", model: "claude-opus-5-6" },
    { label: "Claude Sonnet 5.5", model: "claude-sonnet-5-5" },
    { label: "Claude Haiku 5.5 (Search)", model: "claude-haiku-5-5" },
    { label: "Claude Sonnet 4.6", model: "claude-sonnet-4-6" },
  ],
  codex: [
    { label: "GPT-6.3 Astra (XHigh)", model: "gpt-6.3-astra:xhigh" },
    { label: "GPT-6.3 Astra", model: "gpt-6.3-astra" },
    { label: "GPT-6 Luna (Search)", model: "gpt-6-luna" },
    { label: "GPT-5.4", model: "gpt-5.4" },
    { label: "o3", model: "o3" },
  ],
  master: [
    { label: "Neon (Agy) → GPT-6.3 Astra", model: "agy:gemini-4-neon-high -> codex:gpt-6.3-astra" },
    {
      label: "Neon XHigh → GPT-6.3 Astra XHigh",
      model: "agy:gemini-4-neon-xhigh -> codex:gpt-6.3-astra:xhigh",
    },
    {
      label: "Neon (Pi) → GPT-6.3 Astra",
      model: "pi:google-ai-ultra/gemini-4-neon -> codex:gpt-6.3-astra",
    },
    { label: "Claude Opus → GPT-6.3 Astra", model: "claude:claude-opus-5-6 -> codex:gpt-6.3-astra" },
    { label: "Neon (Agy) → Claude Opus 5.6", model: "agy:gemini-4-neon-high -> claude:claude-opus-5-6" },
  ],
};

export const FALLBACK_LLM_BUILDING_MODEL_PRESETS: ModelPresetOption[] = [
  { label: "Pi · Gemini 4 Neon (XHigh)", model: "pi/google-ai-ultra/gemini-4-neon:xhigh" },
  { label: "Pi · Gemini 4 Neon", model: "pi/google-ai-ultra/gemini-4-neon" },
  { label: "Pi · Gemini 4 Hydrogen (Fast)", model: "pi/google-ai-ultra/gemini-4-hydrogen" },
  { label: "Agy 3P · Claude Opus 5.6 (High)", model: "agy/claude-opus-5-6-high" },
  { label: "Agy 3P · Claude Sonnet 5.5 (High)", model: "agy/claude-sonnet-5-5-high" },
  { label: "Agy 3P · Claude Sonnet 5.5 (Low)", model: "agy/claude-sonnet-5-5-low" },
  { label: "Agy · Gemini 4 Neon (XHigh)", model: "agy/gemini-4-neon-xhigh" },
  { label: "Agy · Gemini 4 Hydrogen (Med)", model: "agy/gemini-4-hydrogen-medium" },
  { label: "Decisions API · gemini-decision-2 (Router)", model: "decisions/gemini-decision-2" },
  { label: "Decisions API · gemini-decision-1 (Router)", model: "decisions/gemini-decision-1" },
  { label: "TypeSafe Jev · jev-latest (Router)", model: "jev/jev-latest" },
  { label: "Claude CLI · Opus", model: "claude-cli/opus" },
  { label: "Claude CLI · Sonnet", model: "claude-cli/sonnet" },
  { label: "Codex · GPT-6.3 Astra (XHigh)", model: "codex/gpt-6.3-astra:xhigh" },
  { label: "Codex · GPT-6.3 Astra", model: "codex/gpt-6.3-astra" },
  { label: "OpenAI API · GPT-5.4", model: "openai/gpt-5.4" },
  { label: "Local · Ollama Auto", model: "local/ollama-auto" },
];

function dedupePresets(list: ModelPresetOption[]): ModelPresetOption[] {
  const seen = new Set<string>();
  const out: ModelPresetOption[] = [];
  for (const item of list) {
    const key = item.model.trim().toLowerCase();
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push(item);
  }
  return out;
}

/** Merge live `/api/catalog` defaults with clean offline fallbacks. */
export function resolveBuilderDefaultModels(
  catalog?: ModelCatalogSnapshot | null
): Record<string, string> {
  const out = { ...FALLBACK_BUILDER_DEFAULT_MODEL_BY_HARNESS };
  if (catalog?.default_codex_model?.trim()) {
    out.codex = catalog.default_codex_model.trim();
  }
  if (catalog?.default_agy_model?.trim()) {
    out.agy = catalog.default_agy_model.trim();
  }
  if (catalog?.master_presets && catalog.master_presets.length > 0) {
    const firstSpec = catalog.master_presets[0].spec?.trim();
    if (firstSpec) out.master = firstSpec;
  }
  return out;
}

/** Derive per-harness builder presets from `/api/catalog`, retaining curated fallbacks. */
export function resolveBuilderModelPresets(
  catalog?: ModelCatalogSnapshot | null
): Record<string, ModelPresetOption[]> {
  const result: Record<string, ModelPresetOption[]> = {
    pi: [...FALLBACK_BUILDER_MODEL_PRESETS.pi],
    agy: [...FALLBACK_BUILDER_MODEL_PRESETS.agy],
    claude: [...FALLBACK_BUILDER_MODEL_PRESETS.claude],
    codex: [...FALLBACK_BUILDER_MODEL_PRESETS.codex],
    master: [...FALLBACK_BUILDER_MODEL_PRESETS.master],
  };

  if (catalog?.master_presets && catalog.master_presets.length > 0) {
    result.master = dedupePresets([
      ...catalog.master_presets.map((p) => ({ label: p.label, model: p.spec })),
      ...result.master,
    ]);
  }

  for (const entry of catalog?.models ?? []) {
    const spec = entry.model_id?.trim();
    if (!spec) continue;
    const label = spec;
    const lower = spec.toLowerCase();
    if (lower.startsWith("pi/")) {
      result.pi.unshift({ label, model: spec.slice(3) });
    } else if (lower.startsWith("agy/")) {
      result.agy.unshift({ label, model: spec.slice(4) });
    } else if (lower.startsWith("codex/")) {
      result.codex.unshift({ label, model: spec.slice(6) });
    } else if (lower.startsWith("claude-cli/")) {
      result.claude.unshift({ label, model: spec.slice(11) });
    } else if (entry.harness && result[entry.harness]) {
      result[entry.harness].unshift({ label, model: spec });
    }
  }

  for (const key of Object.keys(result)) {
    result[key] = dedupePresets(result[key]);
  }
  return result;
}

/** Derive control-plane LLM building model presets from `/api/catalog` + curated defaults. */
export function resolveLlmBuildingModelPresets(
  catalog?: ModelCatalogSnapshot | null
): ModelPresetOption[] {
  const fromCatalog: ModelPresetOption[] = (catalog?.models ?? [])
    .filter((m) => Boolean(m.model_id?.trim()))
    .map((m) => ({
      label: m.provider_pool ? `${m.model_id.trim()} (${m.provider_pool})` : m.model_id.trim(),
      model: m.model_id.trim(),
    }));
  return dedupePresets([...FALLBACK_LLM_BUILDING_MODEL_PRESETS, ...fromCatalog]);
}
