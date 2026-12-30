import { FormEvent, useId, useMemo, useState } from "react";
import { Crosshair, RefreshCw } from "lucide-react";

import { DimensionToggle, type RenderDimension } from "./DimensionToggle";
import { drawingBudget, focusRecordId, focusSuggestions, modelCounts, suggestedLimit } from "./drawingBudget";
import { colorForToken } from "./modelColors";
import type { FlightDeckSnapshot, FlightDeckVisualProjection } from "./types";

interface DrawingBudgetPanelProps {
  /** The snapshot that is over the budget, and so is not drawn. */
  snapshot: FlightDeckSnapshot;
  budget: number;
  dimension: RenderDimension;
  /** The per-model limit the snapshot was loaded with. */
  limit: number;
  visualProjection: FlightDeckVisualProjection | null;
  /** Opens the focus view on a record, as the query bar's Focus does. */
  onFocusRecord?: (model: string, id: string) => void;
  /** Loads the snapshot again with another per-model limit. */
  onReload: (limit: number) => void;
  onDrawAnyway: () => void;
  /** Set while a reload or refresh is on its way. */
  busy?: boolean;
  onRefresh?: () => void;
  onDimensionChange?: (dimension: RenderDimension) => void;
}

const NUMBER = new Intl.NumberFormat("en");
const count = (value: number, one: string, many: string) => `${NUMBER.format(value)} ${value === 1 ? one : many}`;

/**
 * Stands where the graph would be when a snapshot is over the drawing budget: what was loaded,
 * model by model, and the three ways on. Nothing is laid out or drawn while it is shown.
 */
export function DrawingBudgetPanel({
  snapshot,
  budget,
  dimension,
  limit,
  visualProjection,
  onFocusRecord,
  onReload,
  onDrawAnyway,
  busy = false,
  onRefresh,
  onDimensionChange
}: DrawingBudgetPanelProps) {
  const id = useId();
  const counts = useMemo(() => modelCounts(snapshot.nodes), [snapshot]);
  const records = snapshot.nodes.length;
  // The other view may have room for what this one does not.
  const other: RenderDimension = dimension === "2d" ? "3d" : "2d";
  const otherFits = onDimensionChange !== undefined && records <= drawingBudget(other);

  // Focus: any model of the schema, those with loaded records first.
  const focusModels = useMemo(() => {
    const loaded = counts.map((entry) => entry.model);
    return [...loaded, ...snapshot.nodeModels.filter((model) => !loaded.includes(model)).sort()];
  }, [counts, snapshot]);
  const [chosenModel, setChosenModel] = useState("");
  const focusModel = focusModels.includes(chosenModel) ? chosenModel : focusModels[0] ?? "";
  const [typed, setTyped] = useState("");
  const suggestions = useMemo(() => focusSuggestions(snapshot.nodes, focusModel, typed), [snapshot, focusModel, typed]);
  const submitFocus = (event: FormEvent) => {
    event.preventDefault();
    const record = focusRecordId(snapshot.nodes, focusModel, typed);
    if (focusModel && record) onFocusRecord?.(focusModel, record);
  };

  // Fewer records: the limit that would have fitted is offered, and can be changed.
  const suggested = useMemo(() => suggestedLimit(counts, budget, limit), [counts, budget, limit]);
  const [typedLimit, setTypedLimit] = useState<string | null>(null);
  const limitText = typedLimit ?? String(suggested);
  const newLimit = Number(limitText);
  const limitUsable = limitText.trim() !== "" && Number.isInteger(newLimit) && newLimit >= 1 && newLimit <= 25000;
  const submitLimit = (event: FormEvent) => {
    event.preventDefault();
    if (limitUsable) onReload(newLimit);
  };

  return (
    <section
      className="graph-shell drawing-budget"
      aria-labelledby={`${id}-heading`}
      data-testid="drawing-budget"
      data-records={records}
      data-links={snapshot.edges.length}
      data-budget={budget}
      data-limit={limit}
    >
      {(onDimensionChange || onRefresh) && (
        <div className="graph-toolbar">
          {onDimensionChange && <DimensionToggle value={dimension} onChange={onDimensionChange} />}
          {onRefresh && <button type="button" className="icon-button" title="Reload the snapshot from the service" aria-label="Refresh snapshot" onClick={onRefresh} disabled={busy} aria-busy={busy}>
            <RefreshCw size={17} className={busy ? "icon-spin" : ""} aria-hidden="true" />
          </button>}
        </div>
      )}
      <div className="drawing-budget-body">
        <h2 id={`${id}-heading`}>Too many records to draw</h2>
        <p className="drawing-budget-summary">
          There are {count(records, "record", "records")} and {count(snapshot.edges.length, "link", "links")} to draw.
          The {dimension.toUpperCase()} view draws up to {NUMBER.format(budget)} records without asking, so nothing is drawn yet.
        </p>
        {otherFits && (
          <p className="drawing-budget-other">
            The {other.toUpperCase()} view draws up to {NUMBER.format(drawingBudget(other))}, so it can show these. Switch with the {other.toUpperCase()} button above.
          </p>
        )}

        <section className="drawing-budget-counts" aria-labelledby={`${id}-counts`}>
          <h3 id={`${id}-counts`}>Records by model</h3>
          <ul>
            {counts.map((entry) => (
              <li key={entry.model} data-model={entry.model} data-count={entry.count}>
                <span className="model-swatch" style={{ backgroundColor: colorForToken(visualProjection?.nodeModels.find((hint) => hint.model === entry.model)?.colorToken, entry.model) }} />
                <span className="drawing-budget-model">{entry.model}</span>
                <span className="drawing-budget-count">{NUMBER.format(entry.count)}</span>
              </li>
            ))}
          </ul>
        </section>

        <div className="drawing-budget-choices">
          {onFocusRecord && (
            <form className="drawing-budget-choice" aria-labelledby={`${id}-focus`} onSubmit={submitFocus}>
              <h3 id={`${id}-focus`}>Focus on one record</h3>
              <p>Show one record and what is linked to it.</p>
              <label>
                Model
                <select value={focusModel} onChange={(event) => { setChosenModel(event.target.value); setTyped(""); }}>
                  {focusModels.map((model) => <option value={model} key={model}>{model}</option>)}
                </select>
              </label>
              <label>
                Record name or id
                <input value={typed} onChange={(event) => setTyped(event.target.value)} list={`${id}-records`} autoComplete="off" placeholder={suggestions[0]?.id ?? "520"} />
              </label>
              <datalist id={`${id}-records`}>
                {suggestions.map((record) => <option value={record.id} label={record.label} key={record.id} />)}
              </datalist>
              <button type="submit" disabled={!focusModel || typed.trim() === ""}>
                <Crosshair size={16} aria-hidden="true" />
                Focus
              </button>
            </form>
          )}

          <form className="drawing-budget-choice" aria-labelledby={`${id}-limit`} onSubmit={submitLimit}>
            <h3 id={`${id}-limit`}>Load fewer records</h3>
            <p>Each model loads up to {NUMBER.format(limit)} records now. To keep a new limit after this visit, save the profile.</p>
            <label>
              Records per model
              <input type="number" min="1" max="25000" step="1" value={limitText} onChange={(event) => setTypedLimit(event.target.value)} />
            </label>
            <button type="submit" disabled={busy || !limitUsable}>
              <RefreshCw size={16} className={busy ? "icon-spin" : ""} aria-hidden="true" />
              Reload
            </button>
          </form>

          <div className="drawing-budget-choice" role="group" aria-labelledby={`${id}-all`}>
            <h3 id={`${id}-all`}>Draw everything</h3>
            <p>Lay out and draw all {count(records, "record", "records")}. The tab may stop responding while it works. You will not be asked again until you disconnect.</p>
            <button type="button" className="secondary-button" onClick={onDrawAnyway}>Draw anyway</button>
          </div>
        </div>
      </div>
    </section>
  );
}
