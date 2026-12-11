export type RenderDimension = "2d" | "3d";

export const RENDER_DIMENSION_STORAGE_KEY = "grm-flight-deck.render-dimension.v1";

export function readRenderDimension(storage: Pick<Storage, "getItem"> | undefined): RenderDimension {
  try {
    return storage?.getItem(RENDER_DIMENSION_STORAGE_KEY) === "3d" ? "3d" : "2d";
  } catch {
    return "2d"; // storage blocked: stay in the default view
  }
}

export function writeRenderDimension(storage: Pick<Storage, "setItem"> | undefined, dimension: RenderDimension) {
  try {
    storage?.setItem(RENDER_DIMENSION_STORAGE_KEY, dimension);
  } catch {
    // storage full or blocked: the choice lasts for this page only
  }
}

export function DimensionToggle({ value, onChange }: { value: RenderDimension; onChange: (value: RenderDimension) => void }) {
  return (
    <span className="dimension-toggle" role="group" aria-label="View dimension">
      {(["2d", "3d"] as const).map((dimension) => (
        <button
          key={dimension}
          type="button"
          className={value === dimension ? "active" : ""}
          aria-pressed={value === dimension}
          onClick={() => onChange(dimension)}
        >
          {dimension.toUpperCase()}
        </button>
      ))}
    </span>
  );
}
