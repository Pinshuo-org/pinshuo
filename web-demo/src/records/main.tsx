/** The records center, built from records/web unchanged, over made-up data. */
import { createRoot } from "react-dom/client";
import { App } from "records-app";
import { startShell } from "../shell";
import { readLocale } from "../strings";
import { installMock } from "./mock";
import "./records.css";

/** The overview panels, by where they lead: the tours point at them. records/web stays unaware of the demo. */
const PANELS: Record<string, string> = {
  "#/stats/output": "today",
  "#/quality/pinyin": "quality",
  "#/quality/speech": "speech",
  "#/stats/hourly": "rhythm",
};

export function markPanels(): void {
  for (const [href, name] of Object.entries(PANELS)) {
    const panel = document.querySelector<HTMLElement>(`.panel[data-href="${href}"]`);
    if (panel && !panel.dataset.tour) panel.dataset.tour = `panel-${name}`;
  }
}

installMock();
new MutationObserver(markPanels).observe(document.getElementById("root")!, { subtree: true, childList: true });
// The records center keeps its language in the same key, so read it on every use.
const shell = startShell("records", readLocale, "[data-tour='panel-today']", "floating");
createRoot(document.getElementById("root")!).render(<App />);
new MutationObserver(shell.refresh).observe(document.documentElement, { attributes: true, attributeFilter: ["lang"] });
shell.start();
