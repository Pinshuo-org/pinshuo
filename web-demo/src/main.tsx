import { createRoot } from "react-dom/client";
import { startShell } from "./shell";
import { readLocale } from "./strings";
import "./styles.css";
import { App } from "./ui/App";

const dark = window.matchMedia("(prefers-color-scheme: dark)");
const applyScheme = () => document.documentElement.classList.toggle("dark", dark.matches);
dark.addEventListener("change", applyScheme);
applyScheme();

let locale = readLocale();
// The tours start once the dictionary is in: the card cannot appear before.
const shell = startShell("playground", () => locale, "[data-ready]", "top");
createRoot(document.getElementById("root")!).render(
  <App
    initialLocale={locale}
    onLocale={(next) => {
      locale = next;
      shell.refresh();
    }}
  />,
);
shell.start();
