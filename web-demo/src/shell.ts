/** What both pages share: the demo bar and the guided tours. */
import { mountDemoBar, type DemoBarHandle, type DemoBarItem, type MountDemoBarOptions } from "@hagicode/ui/demo-bar";
import { createDemoTours } from "@hagicode/ui/demo-tour";
import { demoCatalogs, demoTours, isRecordsTour, tourLabels } from "./tours";
import { LINKS, STRINGS, type Locale } from "./strings";

type Page = "playground" | "records";

/** The address of the demo's first page, which the records page is one folder below. */
const root = (page: Page) => new URL(page === "records" ? "../" : "./", window.location.href);

export function tourAddress(page: Page, id: string): string {
  return new URL(`${isRecordsTour(id) ? "records/" : "./"}?tour=${encodeURIComponent(id)}`, root(page)).href;
}

/**
 * The tour list links to `/?tour=<id>`, the root of the domain. The demo may live under a path, and some tours belong
 * to the other page, so the links are rewritten as they appear.
 */
function rewriteTourLinks(page: Page): void {
  const doc = document;
  new MutationObserver(() => {
    for (const link of doc.querySelectorAll<HTMLAnchorElement>('a[href^="/?tour="]')) {
      link.href = tourAddress(page, new URLSearchParams(link.getAttribute("href")!.slice(2)).get("tour")!);
    }
  }).observe(doc.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ["href"] });
}

export function startShell(page: Page, locale: () => Locale, readySelector: string, placement: "top" | "floating") {
  rewriteTourLinks(page);
  const requested = new URL(window.location.href).searchParams.get("tour");
  // A link to the other page's tour, opened here.
  if (requested && isRecordsTour(requested) !== (page === "records") && demoTours("en").some((tour) => tour.id === requested)) {
    window.location.replace(tourAddress(page, requested));
  }
  const tours = createDemoTours({
    tours: () => demoTours(locale()),
    catalogs: () => demoCatalogs(locale()),
    labels: () => tourLabels(locale()),
    readySelector,
    onFail: () => bar?.flash(locale() === "zh" ? "导览在这一步停住了，请重置后再试。" : "The tour stopped here. Reset and try again."),
  });

  const props = (): MountDemoBarOptions => {
    const text = STRINGS[locale()];
    const items: DemoBarItem[] = [
      { label: text.download, href: LINKS.download, primary: true },
      { label: text.tours, onClick: () => tours.open() },
      {
        label: page === "records" ? text.toPlayground : text.toRecords,
        onClick: () => window.location.assign(new URL(page === "records" ? "./" : "records/", root(page))),
      },
      { label: text.docs, href: LINKS.docs(locale()) },
      { label: text.reset, onClick: () => window.location.assign(window.location.pathname) },
    ];
    return { title: text.barTitle, notice: text.barNotice, collapseLabel: text.collapse, expandLabel: text.expand, items, placement };
  };
  const bar: DemoBarHandle | undefined = mountDemoBar(props());
  return { start: tours.start, refresh: () => bar.update(props()) };
}
