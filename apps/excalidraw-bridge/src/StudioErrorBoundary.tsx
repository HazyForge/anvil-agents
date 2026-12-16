import React from "react";
import { AnvilErrorBoundary } from "@anvil/ui";

function resetStudioLayoutToFactory(): void {
  try {
    for (const key of Object.keys(window.localStorage)) {
      if (key.startsWith("anvil_studio_layout")) {
        window.localStorage.removeItem(key);
      }
    }
  } catch {
    // ignore storage failures
  }
  const url = new URL(window.location.href);
  url.searchParams.set("view", "factory");
  url.searchParams.delete("project");
  url.searchParams.delete("work");
  window.history.replaceState({}, "", url.toString());
}

export const StudioErrorBoundary: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <AnvilErrorBoundary
    appName="Anvil Studio"
    theme="light"
    subtitle="Your daemon state is unaffected. Resetting the view clears persisted layout state and returns to Factory."
    primaryActionLabel="Reset View to Factory"
    onPrimaryAction={resetStudioLayoutToFactory}
  >
    {children}
  </AnvilErrorBoundary>
);
