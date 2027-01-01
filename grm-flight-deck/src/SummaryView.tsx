import { FormEvent, ReactNode, useId, useMemo, useState } from "react";
import { ArrowRight, Crosshair, RefreshCw } from "lucide-react";

import { colorForToken } from "./modelColors";
import { formatCount, formatShare, workspaceSummary, type SummaryField } from "./workspaceSummary";
import type { FlightDeckVisualProjection, FlightDeckWorkspaceOverview } from "./types";

interface SummaryViewProps {
  /** The connected workspace's schema and counts. Null when nothing is connected. */
  overview: FlightDeckWorkspaceOverview | null;
  /** The per-model limit the Data view loads with. */
  limit: number;
  /** Set while a connection is being made. */
  connecting: boolean;
  visualProjection: FlightDeckVisualProjection | null;
  onOpenData: () => void;
  onOpenSchema: () => void;
  /** Opens the focus view on a record, as the query bar's Focus does. */
  onFocusRecord: (model: string, id: string) => void;
  onRefresh: () => void;
  refreshing: boolean;
}

/**
 * One part of the Summary page. The page is a list of these, each on its own, so another (the
 * workspace's MCP connection details are the next one planned) is added by writing one more.
 */
function SummarySection({ name, title, note, children }: { name: string; title: string; note?: string; children: ReactNode }) {
  const id = useId();
  return (
    <section className={`summary-section summary-${name}`} aria-labelledby={id} data-testid={`summary-${name}`}>
      <div className="summary-section-heading">
        <h3 id={id}>{title}</h3>
        {note && <p className="summary-section-note">{note}</p>}
      </div>
      {children}
    </section>
  );
}

function Fields({ fields }: { fields: SummaryField[] }) {
  if (fields.length === 0) return <span className="summary-none">none listed</span>;
  return (
    <ul className="summary-fields">
      {fields.map((field) => (
        <li key={field.name} className={field.id ? "id" : field.required ? "required" : "optional"} data-field={field.name}>
          <span className="summary-field-name">{field.name}{!field.id && !field.required ? "?" : ""}</span>
          <span className="summary-field-type">{field.id ? "id" : field.valueType}</span>
        </li>
      ))}
    </ul>
  );
}

/**
 * The Summary page: where every workspace opens. It says what the workspace holds from its
 * schema and its aggregate counts (see src/workspaceSummary.ts), so it costs the same for a
 * workspace of any size, and no record is loaded to show it.
 */
export function SummaryView({ overview, limit, connecting, visualProjection, onOpenData, onOpenSchema, onFocusRecord, onRefresh, refreshing }: SummaryViewProps) {
  const id = useId();
  const summary = useMemo(() => (overview ? workspaceSummary(overview, limit) : null), [overview, limit]);
  const [chosenModel, setChosenModel] = useState("");
  const [typedId, setTypedId] = useState("");

  if (!summary) {
    return (
      <section className="summary-view" aria-label="Workspace summary" data-testid="workspace-summary" data-state={connecting ? "connecting" : "idle"}>
        <div className="summary-body">
          <h2>Summary</h2>
          {connecting
            ? <p className="summary-lead" role="status"><span className="spinner" aria-hidden="true" /> Reading the workspace's schema and counts.</p>
            : <p className="summary-lead">Connect to a workspace to see what it holds. The summary is made from the schema and the record counts alone, so it is quick for a workspace of any size.</p>}
        </div>
      </section>
    );
  }

  const { totals, models, links, budget } = summary;
  // Focus is offered on the models that have records, in the page's order.
  const focusModels = models.filter((model) => !model.empty).map((model) => model.name);
  const focusModel = focusModels.includes(chosenModel) ? chosenModel : focusModels[0] ?? "";
  const submitFocus = (event: FormEvent) => {
    event.preventDefault();
    if (focusModel && typedId.trim()) onFocusRecord(focusModel, typedId.trim());
  };
  const swatch = (model: string) => (
    <span className="model-swatch" style={{ backgroundColor: colorForToken(visualProjection?.nodeModels.find((hint) => hint.model === model)?.colorToken, model) }} />
  );
  const largest = models[0]?.records ?? 0;
  const overBudget = budget.over2d ? "2d 3d" : budget.over3d ? "3d" : "none";

  return (
    <section
      className="summary-view"
      aria-labelledby={`${id}-heading`}
      data-testid="workspace-summary"
      data-state="ready"
      data-workspace={summary.workspace}
      data-records={totals.records}
      data-links={totals.links}
    >
      <div className="summary-body">
        <header className="summary-header">
          <div>
            <p className="eyebrow">Workspace summary</p>
            <h2 id={`${id}-heading`}>{summary.workspace}</h2>
            <p className="summary-meta">Backend {summary.backend}. Made from the schema and the record counts; no records are loaded.</p>
          </div>
          <button type="button" className="icon-button" title="Read the schema and counts again" aria-label="Refresh summary" onClick={onRefresh} disabled={refreshing} aria-busy={refreshing}>
            <RefreshCw size={17} className={refreshing ? "icon-spin" : ""} aria-hidden="true" />
          </button>
        </header>

        <p className="summary-lead" data-testid="summary-description">
          {summary.description.map((sentence, index) => <span key={index}>{sentence} </span>)}
        </p>

        <dl className="summary-totals" data-testid="summary-totals">
          {([["records", "Records", totals.records], ["links", "Links", totals.links], ["models", "Models", totals.models], ["link-models", "Link models", totals.linkModels]] as const).map(([key, label, value]) => (
            <div key={key} data-total={key} data-value={value}>
              <dt>{label}</dt>
              <dd>{formatCount(value)}</dd>
            </div>
          ))}
        </dl>

        <SummarySection name="ways-on" title="Ways on">
          <div className="summary-choices">
            <div className={`summary-choice${budget.over2d ? " over-budget" : ""}`} role="group" aria-labelledby={`${id}-data`} data-testid="summary-data-choice" data-over-budget={overBudget} data-data-records={budget.dataRecords} data-limit={budget.limit}>
              <h4 id={`${id}-data`}>Open the data</h4>
              <p data-testid="summary-budget-note">{summary.budgetNote}</p>
              <button type="button" onClick={onOpenData} data-testid="summary-open-data">
                <ArrowRight size={16} aria-hidden="true" />
                Open Data
              </button>
            </div>

            <form className="summary-choice" aria-labelledby={`${id}-focus`} onSubmit={submitFocus} data-testid="summary-focus">
              <h4 id={`${id}-focus`}>Focus on one record</h4>
              <p>Show one record and what is linked to it. Only those records are fetched.</p>
              <label>
                Model
                <select value={focusModel} onChange={(event) => setChosenModel(event.target.value)} disabled={focusModels.length === 0}>
                  {focusModels.map((model) => <option value={model} key={model}>{model}</option>)}
                </select>
              </label>
              <label>
                Record id
                <input value={typedId} onChange={(event) => setTypedId(event.target.value)} placeholder="520" inputMode="numeric" autoComplete="off" disabled={focusModels.length === 0} />
              </label>
              <button type="submit" disabled={!focusModel || typedId.trim() === ""}>
                <Crosshair size={16} aria-hidden="true" />
                Focus
              </button>
            </form>

            <div className="summary-choice" role="group" aria-labelledby={`${id}-schema`}>
              <h4 id={`${id}-schema`}>See the model definitions</h4>
              <p>The Schema tab draws the models and the links allowed between them, with every field. It reads the schema only.</p>
              <button type="button" className="secondary-button" onClick={onOpenSchema} data-testid="summary-open-schema">
                <ArrowRight size={16} aria-hidden="true" />
                Open Schema
              </button>
            </div>
          </div>
        </SummarySection>

        <SummarySection name="models" title="Models" note="Most records first, then by name. A ? marks an optional field.">
          {models.length === 0 ? <p className="summary-none">The schema defines no models.</p> : (
            <table className="summary-table">
              <thead>
                <tr>
                  <th scope="col">Model</th>
                  <th scope="col" className="number">Records</th>
                  <th scope="col" className="summary-share-heading">Share</th>
                  <th scope="col">Fields</th>
                </tr>
              </thead>
              <tbody>
                {models.map((model) => (
                  <tr key={model.name} className={model.empty ? "empty" : ""} data-model={model.name} data-count={model.records}>
                    <th scope="row"><span className="summary-model-name">{swatch(model.name)}<span>{model.name}</span></span></th>
                    <td className="number">{model.empty ? <span className="summary-empty">empty</span> : formatCount(model.records)}</td>
                    <td className="summary-share">
                      {/* The bar is the record count against the largest model's; the figure is the share of all records. */}
                      <span className="summary-bar" aria-hidden="true"><span style={{ width: `${largest > 0 ? (model.records / largest) * 100 : 0}%` }} /></span>
                      <span className="summary-share-figure">{formatShare(model.share)}</span>
                    </td>
                    <td className="summary-fields-cell"><Fields fields={model.fields} /></td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </SummarySection>

        <SummarySection name="links" title="Links between models" note="Most links first, then by link model. Each link model joins one model to one model, in one direction.">
          {links.length === 0 ? <p className="summary-none">The schema defines no link models.</p> : (
            <table className="summary-table">
              <thead>
                <tr>
                  <th scope="col">From</th>
                  <th scope="col">To</th>
                  <th scope="col">Link model</th>
                  <th scope="col" className="number">Links</th>
                </tr>
              </thead>
              <tbody>
                {links.map((link) => (
                  <tr key={`${link.linkModel}:${link.from}:${link.to}`} className={link.links === 0 ? "empty" : ""} data-link-model={link.linkModel} data-from={link.from} data-to={link.to} data-count={link.links}>
                    <td><span className="summary-model-name">{swatch(link.from)}<span>{link.from}</span></span></td>
                    <td>
                      <span className="summary-model-name">
                        <ArrowRight size={14} className="summary-arrow" aria-label="links to" />
                        {swatch(link.to)}<span>{link.to}</span>
                        {link.self && <span className="summary-tag">itself</span>}
                      </span>
                    </td>
                    <th scope="row" className="summary-link-model">{link.linkModel}</th>
                    <td className="number">{link.links === 0 ? <span className="summary-empty">none</span> : formatCount(link.links)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </SummarySection>
        {/* The next section planned is the workspace's MCP connection details: another SummarySection here. */}
      </div>
    </section>
  );
}
