import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { resolvePage } from "./nav";

/** Goes to a page. Given the element it starts from, the browser morphs that element into the new page where it can. */
export type Navigate = (href: string, from?: HTMLElement | null) => void;

type ViewTransitionLike = { finished: Promise<unknown>; ready: Promise<unknown> };
type WithViewTransitions = Document & { startViewTransition?: (update: () => void) => ViewTransitionLike };

/** The shared name of the element that morphs: an overview panel and the page it opens are the same thing at two sizes. */
export const MORPH_NAME = "morph";

const OVERVIEW_PATH = "/overview";

function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** The overview panel that opens `href`, if the overview is on screen. */
function panelFor(href: string): HTMLElement | null {
  return document.querySelector<HTMLElement>(`.panel[data-href="${href}"]`);
}

export function useHashRoute() {
  const [hash, setHash] = useState(() => window.location.hash);
  const current = useRef(hash);
  // True from the moment the new page is drawn until the transition ends: the page carries the morph name while it does.
  const [morphing, setMorphing] = useState(false);

  const commit = useCallback(() => {
    current.current = window.location.hash;
    setHash(window.location.hash);
  }, []);

  /**
   * Applies a route change, as a morph when the browser can do one and the user has not asked for less motion.
   * Forward (`to` absent): `from` is the clicked panel and the new page takes over its name.
   * Back (`to` given): `from` is the page and `to` finds the panel it came from, which takes the name after the change.
   */
  const run = useCallback(
    (apply: () => void, from: HTMLElement | null, to?: () => HTMLElement | null) => {
      const start = (document as WithViewTransitions).startViewTransition?.bind(document);
      // Without the API (or for someone who asked for less motion) the page simply changes, exactly as a link would.
      if (!from || !start || prefersReducedMotion()) {
        apply();
        return;
      }
      let target: HTMLElement | null = null;
      from.style.viewTransitionName = MORPH_NAME;
      const transition = start(() => {
        flushSync(() => {
          if (!to) setMorphing(true);
          apply();
        });
        if (to) {
          from.style.viewTransitionName = "";
          target = to();
          if (target) target.style.viewTransitionName = MORPH_NAME;
        }
      });
      const done = () => {
        from.style.viewTransitionName = "";
        if (target) target.style.viewTransitionName = "";
        setMorphing(false);
      };
      transition.ready.catch(() => {}); // an aborted transition rejects `ready`; the page has changed all the same
      transition.finished.then(done, done);
    },
    [],
  );

  // Back, forward and plain links change the hash by themselves. Arriving on the overview from another page is the way back from a panel.
  useEffect(() => {
    const onChange = () => {
      const previousHref = `#${resolvePage(current.current).page.path}`;
      const next = resolvePage(window.location.hash).page.path;
      const comingBack = next === OVERVIEW_PATH && previousHref !== `#${OVERVIEW_PATH}`;
      run(commit, comingBack ? document.querySelector<HTMLElement>(".page") : null, () => panelFor(previousHref));
    };
    window.addEventListener("hashchange", onChange);
    return () => window.removeEventListener("hashchange", onChange);
  }, [commit, run]);

  const navigate = useCallback<Navigate>(
    (href, from) => {
      run(() => {
        if (window.location.hash !== href) window.history.pushState(null, "", href);
        commit();
      }, from ?? null);
    },
    [commit, run],
  );

  return { ...resolvePage(hash), navigate, morphing };
}
