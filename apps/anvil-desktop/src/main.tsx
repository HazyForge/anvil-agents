import React from "react";
import ReactDOM from "react-dom/client";
import { AnvilErrorBoundary } from "@anvil/ui";
import { App } from "./App";
import "./styles.css";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <AnvilErrorBoundary
      appName="Anvil Desktop"
      theme="dark"
      subtitle="Your daemon state is unaffected. Retry rendering or reload the window."
      primaryActionLabel="Retry Render"
      onPrimaryAction={() => {}}
    >
      <App />
    </AnvilErrorBoundary>
  </React.StrictMode>
);
