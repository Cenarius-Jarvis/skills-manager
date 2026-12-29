// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  FILTER_EXIT_FADE_MS,
  FILTER_EXIT_PAUSE_MS,
  useDelayedFilterExit,
} from "./useDelayedFilterExit";

function Harness({
  isFiltered,
  resetKey,
  items,
  onReady,
}: {
  isFiltered: boolean;
  resetKey: string;
  items: { name: string; active: boolean }[];
  onReady: (api: ReturnType<typeof useDelayedFilterExit>) => void;
}) {
  const exit = useDelayedFilterExit(isFiltered, resetKey);
  onReady(exit);
  const visible = items.filter((item) => {
    const matches = !isFiltered || item.active;
    return matches || exit.isHeldVisible(item.name);
  });
  return (
    <div>
      {visible.map((item) => (
        <div
          key={item.name}
          data-testid={`item-${item.name}`}
          data-phase={exit.getPhase(item.name) ?? "steady"}
        >
          {item.name}
        </div>
      ))}
    </div>
  );
}

describe("useDelayedFilterExit", () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("holds a toggled item for 900ms, fades for 250ms, then removes it", async () => {
    let api!: ReturnType<typeof useDelayedFilterExit>;
    const render = (items: { name: string; active: boolean }[], resetKey = "k1") =>
      act(async () => {
        root.render(
          <Harness
            isFiltered
            resetKey={resetKey}
            items={items}
            onReady={(next) => {
              api = next;
            }}
          />
        );
      });

    await render([
      { name: "arxiv", active: true },
      { name: "dogfood", active: true },
    ]);

    // Toggle arxiv off while under active filter.
    await act(async () => {
      api.markToggled("arxiv", true);
    });
    await render([
      { name: "arxiv", active: false },
      { name: "dogfood", active: true },
    ]);

    expect(host.querySelector('[data-testid="item-arxiv"]')?.getAttribute("data-phase")).toBe(
      "pausing"
    );

    // Still visible at 899ms (prevents dogfood from jumping under cursor).
    await act(async () => {
      vi.advanceTimersByTime(FILTER_EXIT_PAUSE_MS - 1);
    });
    expect(host.querySelector('[data-testid="item-arxiv"]')?.getAttribute("data-phase")).toBe(
      "pausing"
    );

    // At 900ms transitions into fading phase.
    await act(async () => {
      vi.advanceTimersByTime(1);
    });
    expect(host.querySelector('[data-testid="item-arxiv"]')?.getAttribute("data-phase")).toBe(
      "fading"
    );

    // After 250ms fade, item leaves the filtered list.
    await act(async () => {
      vi.advanceTimersByTime(FILTER_EXIT_FADE_MS);
    });
    expect(host.querySelector('[data-testid="item-arxiv"]')).toBeNull();
    expect(host.querySelector('[data-testid="item-dogfood"]')).not.toBeNull();
  });

  it("cancels exit when re-toggled during the 900ms pause (undo) and resets on filter change", async () => {
    let api!: ReturnType<typeof useDelayedFilterExit>;
    const render = (items: { name: string; active: boolean }[], resetKey = "k1") =>
      act(async () => {
        root.render(
          <Harness
            isFiltered
            resetKey={resetKey}
            items={items}
            onReady={(next) => {
              api = next;
            }}
          />
        );
      });

    await render([{ name: "arxiv", active: true }]);

    await act(async () => {
      api.markToggled("arxiv", true);
    });
    await render([{ name: "arxiv", active: false }]);

    await act(async () => {
      vi.advanceTimersByTime(400);
    });
    // Undo: re-enable arxiv during the pause window.
    await act(async () => {
      api.markToggled("arxiv", false);
    });
    await render([{ name: "arxiv", active: true }]);

    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    expect(host.querySelector('[data-testid="item-arxiv"]')?.getAttribute("data-phase")).toBe(
      "steady"
    );

    // Toggle off again, then change resetKey (e.g. switch filter tab) -> immediately clears.
    await act(async () => {
      api.markToggled("arxiv", true);
    });
    await render([{ name: "arxiv", active: false }], "k1");
    expect(host.querySelector('[data-testid="item-arxiv"]')).not.toBeNull();

    await render([{ name: "arxiv", active: false }], "k2");
    expect(host.querySelector('[data-testid="item-arxiv"]')).toBeNull();
  });
});
