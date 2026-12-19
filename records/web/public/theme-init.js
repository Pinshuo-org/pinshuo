// Runs before the first paint (see index.html): puts the stored or system theme on <html data-theme> so a dark theme never flashes light.
// The same decision is made by theme.tsx once the page is up; keep the storage key and the rule in step with it.
(function () {
  try {
    var stored = localStorage.getItem("pinshuo-records.theme");
    var dark = stored === "dark" || (stored !== "light" && window.matchMedia("(prefers-color-scheme: dark)").matches);
    document.documentElement.dataset.theme = dark ? "dark" : "light";
  } catch (e) {
    // storage or matchMedia unavailable: the page stays light until theme.tsx runs
  }
})();
