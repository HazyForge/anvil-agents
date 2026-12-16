/** Shared chat widget DTOs and normalization helpers for Studio & Anvil Desktop. */

export interface ArtifactGalleryItemDto {
  artifact_id: string;
  project_id: string;
  title: string;
  caption?: string | null;
  artifact_kind: string;
  mime_type: string;
  url: string;
  size_bytes: number;
  source_kind: string;
  retention: string;
  expires_at?: string | null;
  duration_ms?: number | null;
}

export interface ArtifactGalleryDto {
  project_id: string;
  title: string;
  summary?: string | null;
  artifacts: ArtifactGalleryItemDto[];
}

/**
 * Normalize legacy `allow_multiple` vs canonical `multi_select` flags on structured questions
 * identically across Studio and Anvil Desktop.
 */
export function normalizeQuestionMultiSelect(q: {
  multi_select?: boolean | null;
  allow_multiple?: boolean | null;
}): boolean {
  return Boolean(q.multi_select ?? q.allow_multiple);
}

/** Resolve a relative artifact URL (`/v1/artifacts/...` or `/api/artifacts/...`) against a daemon base URL. */
export function resolveArtifactUrl(
  rawUrl: string,
  daemonBaseUrl?: string | null,
  bearerToken?: string | null
): string {
  const trimmed = rawUrl.trim();
  if (!trimmed) return "";
  let full = trimmed;
  if (trimmed.startsWith("/") && daemonBaseUrl) {
    full = `${daemonBaseUrl.replace(/\/+$/, "")}${trimmed}`;
  }
  if (bearerToken && bearerToken.trim() && !full.includes("token=")) {
    const sep = full.includes("?") ? "&" : "?";
    full = `${full}${sep}token=${encodeURIComponent(bearerToken.trim())}`;
  }
  return full;
}

export function formatArtifactBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatArtifactDuration(durationMs?: number | null): string | null {
  if (!durationMs || durationMs <= 0) return null;
  const totalSec = Math.max(1, Math.round(durationMs / 1000));
  const min = Math.floor(totalSec / 60);
  const sec = totalSec % 60;
  return min > 0 ? `${min}:${String(sec).padStart(2, "0")}` : `${sec}s`;
}
