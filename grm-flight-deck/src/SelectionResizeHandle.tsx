import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { KeyboardEvent as ReactKeyboardEvent, PointerEvent as ReactPointerEvent } from "react";

// The selection panel's width is a preference of this browser, not of a profile or a workspace,
// so it has its own key beside the other layout choices (hidden bars, 2D or 3D).
export const SELECTION_PANEL_WIDTH_STORAGE_KEY = "grm-flight-deck.selection-panel-width.v1";
export const SELECTION_PANEL_DEFAULT_WIDTH = 310;
export const SELECTION_PANEL_MIN_WIDTH = 240;
export const SELECTION_PANEL_MAX_WIDTH = 720;
/** What the graph beside the panel always keeps, unless the panel is already at its minimum. */
export const SELECTION_PANEL_GRAPH_RESERVE = 480;
const KEY_STEP = 16;
const KEY_STEP_LARGE = 64;
const WIDTH_PROPERTY = "--selection-panel-width";
const RESIZING_CLASS = "selection-panel-resizing";

function readStoredWidth(): number {
  try {
    const stored = Number(window.localStorage.getItem(SELECTION_PANEL_WIDTH_STORAGE_KEY));
    return Number.isFinite(stored) && stored > 0 ? stored : SELECTION_PANEL_DEFAULT_WIDTH;
  } catch {
    return SELECTION_PANEL_DEFAULT_WIDTH;
  }
}

function writeStoredWidth(width: number) {
  try {
    window.localStorage.setItem(SELECTION_PANEL_WIDTH_STORAGE_KEY, String(Math.round(width)));
  } catch {
    // Storage can be unavailable (private mode); the width then lasts for this page only.
  }
}

/** The widest the panel may be in this container: the graph keeps its reserve. */
function maxWidthIn(container: HTMLElement): number {
  const schemaPanel = container.querySelector<HTMLElement>(":scope > .schema-panel");
  const available = container.clientWidth - (schemaPanel?.offsetWidth ?? 0);
  return Math.max(
    SELECTION_PANEL_MIN_WIDTH,
    Math.min(SELECTION_PANEL_MAX_WIDTH, Math.floor(available - SELECTION_PANEL_GRAPH_RESERVE))
  );
}

function clamp(width: number, max: number): number {
  return Math.round(Math.max(SELECTION_PANEL_MIN_WIDTH, Math.min(max, width)));
}

/**
 * The left edge of the selection panel, as a separator that can be dragged or moved with the
 * arrow keys. It is rendered just before the panel, inside the grid that lays the panel out, and
 * sets that grid's `--selection-panel-width`.
 *
 * The remembered width is what was asked for; what is shown is that width clamped to the room
 * there is now, so a window that grows again gives the panel its width back.
 */
export function SelectionResizeHandle({ controls }: { controls: string }) {
  const handleRef = useRef<HTMLDivElement | null>(null);
  const [preferred, setPreferred] = useState(readStoredWidth);
  const [max, setMax] = useState(SELECTION_PANEL_MAX_WIDTH);
  const dragRef = useRef<{ pointerId: number; startX: number; startWidth: number; width: number; frame: number } | null>(null);
  const width = clamp(preferred, max);

  // Measured after every render: opening the Schema catalogue changes the room without resizing
  // the container. setMax with an unchanged number does not render again.
  useLayoutEffect(() => {
    const container = handleRef.current?.parentElement;
    if (container) setMax(maxWidthIn(container));
  });

  useEffect(() => {
    const container = handleRef.current?.parentElement;
    if (!container) return;
    const observer = new ResizeObserver(() => setMax(maxWidthIn(container)));
    observer.observe(container);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    const container = handleRef.current?.parentElement;
    if (!container || dragRef.current) return;
    container.style.setProperty(WIDTH_PROPERTY, `${width}px`);
  }, [width]);

  useLayoutEffect(() => {
    const container = handleRef.current?.parentElement;
    return () => {
      container?.style.removeProperty(WIDTH_PROPERTY);
      document.body.classList.remove(RESIZING_CLASS);
    };
  }, []);

  const commit = useCallback((next: number) => {
    setPreferred(next);
    writeStoredWidth(next);
  }, []);

  const onPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    event.currentTarget.focus();
    dragRef.current = { pointerId: event.pointerId, startX: event.clientX, startWidth: width, width, frame: 0 };
    document.body.classList.add(RESIZING_CLASS);
  };

  // While dragging, the width goes straight to the grid once a frame; React hears of it at the end.
  const onPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    const handle = handleRef.current;
    const container = handle?.parentElement;
    if (!drag || !handle || !container || event.pointerId !== drag.pointerId) return;
    drag.width = clamp(drag.startWidth + drag.startX - event.clientX, maxWidthIn(container));
    if (drag.frame) return;
    drag.frame = window.requestAnimationFrame(() => {
      drag.frame = 0;
      if (dragRef.current !== drag) return;
      container.style.setProperty(WIDTH_PROPERTY, `${drag.width}px`);
      handle.setAttribute("aria-valuenow", String(drag.width));
    });
  };

  const endDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || event.pointerId !== drag.pointerId) return;
    dragRef.current = null;
    if (drag.frame) window.cancelAnimationFrame(drag.frame);
    document.body.classList.remove(RESIZING_CLASS);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
    handleRef.current?.parentElement?.style.setProperty(WIDTH_PROPERTY, `${drag.width}px`);
    if (drag.width !== drag.startWidth) commit(drag.width);
  };

  // The arrows move the separator: left widens the panel, right narrows it.
  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const step = event.shiftKey ? KEY_STEP_LARGE : KEY_STEP;
    let next: number;
    if (event.key === "ArrowLeft") next = width + step;
    else if (event.key === "ArrowRight") next = width - step;
    else if (event.key === "Home") next = SELECTION_PANEL_MIN_WIDTH;
    else if (event.key === "End") next = max;
    else if (event.key === "Enter") next = SELECTION_PANEL_DEFAULT_WIDTH;
    else return;
    event.preventDefault();
    commit(clamp(next, max));
  };

  return (
    <div
      ref={handleRef}
      className="selection-resize-handle"
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize selection details"
      aria-controls={controls}
      aria-valuenow={width}
      aria-valuemin={SELECTION_PANEL_MIN_WIDTH}
      aria-valuemax={max}
      aria-valuetext={`${width} pixels wide`}
      tabIndex={0}
      title="Drag to resize; double-click to reset"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onLostPointerCapture={endDrag}
      onDoubleClick={() => commit(SELECTION_PANEL_DEFAULT_WIDTH)}
      onKeyDown={onKeyDown}
    />
  );
}
