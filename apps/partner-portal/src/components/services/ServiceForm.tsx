"use client";
/** Details and proof of one service, and sending it for approval. */
import { useEffect, useId, useRef, useState } from "react";
import { useTranslations } from "next-intl";
import { Button, FIELD, FOCUS } from "@/components/store/ui";
import { DocumentField, useDocumentName } from "./DocumentField";
import {
  canSend, citiesProblem, type Country, type Details, type Mode, type Problem, type ServiceView, type UploadInput,
} from "@/lib/api/partner-services";

const MODES: Mode[] = ["road", "sea", "air"];
const inactive = "aria-disabled:cursor-not-allowed aria-disabled:opacity-40";

/** What came of a save or an upload; "busy" = another change is still running. */
export type Outcome = Problem | null | "busy";

export function ServiceForm({ view, today, busy, stale, onRetry, onSave, onUpload, onClose }: {
  view: ServiceView;
  today: Date;
  /** Something is running: nothing else starts and the form stays. */
  busy: boolean;
  /** The list could not be read again. */
  stale?: boolean;
  onRetry?: () => void;
  /** Null = saved; the caller then closes the form. */
  onSave: (details: Details, submit: boolean) => Promise<Outcome>;
  onUpload: (input: UploadInput) => Promise<Outcome>;
  onClose: () => void;
}) {
  const t = useTranslations("services");
  const documentName = useDocumentName();
  const id = useId();
  const title = useRef<HTMLHeadingElement>(null);
  // What the partner typed lives here, so a reload of the list keeps it.
  const start = view.pending_details ?? view.details;
  const [country, setCountry] = useState<Country | null>(start.country);
  const [cities, setCities] = useState(start.cities.join(", "));
  const [modes, setModes] = useState<Mode[]>(start.modes);
  const [routes, setRoutes] = useState(start.routes);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [uploading, setUploading] = useState<string | null>(null);

  useEffect(() => { title.current?.focus(); }, []);

  const needsCities = view.service === "pickup" || view.service === "last_mile";
  const freight = view.service === "freight";
  const details: Details = {
    country,
    cities: needsCities ? [...new Set(cities.split(/[,،\n]/).map((c) => c.trim()).filter(Boolean))] : [],
    modes: freight ? modes : [],
    routes: freight ? routes.trim() : "",
  };
  const asked = view.documents.filter((d) => d.country === country);
  // Over the limits not even a draft is kept, so this is said before anything else.
  const limit = citiesProblem(details.cities);
  const missing = limit ?? canSend(view, details);
  const missingText = missing === null ? null
    : missing.startsWith("document:")
      ? t("missing.document", {
        name: documentName(asked.find((d) => `document:${d.code}` === missing) ?? { code: "", name: "" }),
      })
      : t(`missing.${missing}`);
  // A draft of a waiting service would take it back from the company.
  const draft = view.state === "not_offered" || view.state === "draft" || view.state === "sent_back";
  const name = t(`name.${view.service}`);

  async function save(submit: boolean) {
    if (busy || limit !== null || (submit && missing !== null)) return;
    setProblem(null);
    const failed = await onSave(details, submit);
    if (failed !== "busy") setProblem(failed);
  }

  async function upload(input: UploadInput) {
    setUploading(input.code);
    const failed = await onUpload(input);
    setUploading(null);
    return failed;
  }

  return (
    <section aria-labelledby={`${id}-title`} className="space-y-4 border-t border-glass-border pt-4">
      <h4 id={`${id}-title`} ref={title} tabIndex={-1} className={`font-heading text-sm font-semibold text-white ${FOCUS}`}>
        {t("form.title", { service: name })}
      </h4>
      {view.state === "open" && <p className="text-sm text-white/60">{t("form.changeHelp")}</p>}

      <div className="grid gap-3 sm:grid-cols-2">
        <label className="block min-w-0 space-y-1">
          <span className="text-xs text-white/60">{t("form.country")}</span>
          <select
            className={`${FIELD} ${inactive}`}
            aria-disabled={busy}
            value={country ?? ""}
            onChange={(e) => { if (!busy) setCountry((e.target.value || null) as Country | null); }}
          >
            <option value="">{t("form.countryChoose")}</option>
            <option value="UAE">{t("form.UAE")}</option>
            <option value="PH">{t("form.PH")}</option>
          </select>
        </label>

        {needsCities && (
          <div className="min-w-0 space-y-1">
            <label htmlFor={`${id}-cities`} className="block text-xs text-white/60">{t("form.cities")}</label>
            <input
              id={`${id}-cities`}
              className={`${FIELD} read-only:opacity-40`}
              dir="auto"
              aria-describedby={`${id}-cities-help`}
              readOnly={busy}
              value={cities}
              onChange={(e) => setCities(e.target.value)}
            />
            <p id={`${id}-cities-help`} className="text-xs text-white/60">{t("form.citiesHelp")}</p>
          </div>
        )}

        {freight && (
          <>
            <fieldset className="min-w-0 space-y-1">
              <legend className="text-xs text-white/60">{t("form.modes")}</legend>
              <div className="flex flex-wrap gap-x-5">
                {MODES.map((mode) => (
                  <label key={mode} className="flex min-h-[44px] items-center gap-2 text-sm text-white">
                    <input
                      type="checkbox"
                      className={`h-5 w-5 accent-green-signal ${inactive} ${FOCUS}`}
                      aria-disabled={busy}
                      checked={modes.includes(mode)}
                      onChange={(e) => {
                        if (!busy) setModes(e.target.checked ? [...modes, mode] : modes.filter((m) => m !== mode));
                      }}
                    />
                    {t(`form.${mode}`)}
                  </label>
                ))}
              </div>
            </fieldset>
            <div className="min-w-0 space-y-1 sm:col-span-2">
              <label htmlFor={`${id}-routes`} className="block text-xs text-white/60">{t("form.routes")}</label>
              <textarea
                id={`${id}-routes`}
                className={`${FIELD} py-2 read-only:opacity-40`}
                readOnly={busy}
                dir="auto"
                rows={3}
                maxLength={1000}
                aria-describedby={`${id}-routes-help`}
                value={routes}
                onChange={(e) => setRoutes(e.target.value)}
              />
              <p id={`${id}-routes-help`} className="text-xs text-white/60">{t("form.routesHelp")}</p>
            </div>
          </>
        )}
      </div>

      <div className="space-y-2">
        <h4 className="text-xs uppercase tracking-wider text-white/60">{t("form.documents")}</h4>
        {!country ? (
          <p className="text-sm text-white/60">{t("form.chooseCountry")}</p>
        ) : asked.length === 0 ? (
          <p className="text-sm text-white/60">{t("form.noDocuments")}</p>
        ) : (
          <>
            {view.state === "open" && !view.carried_over && view.valid_until && (
              <p className="text-xs text-white/60">{t("form.renewHelp")}</p>
            )}
            <ul className="space-y-2">
              {asked.map((doc) => (
                <DocumentField key={doc.code} doc={doc} today={today} busy={busy} uploading={uploading}
                  stale={stale} onRetry={onRetry} onUpload={upload} />
              ))}
            </ul>
          </>
        )}
      </div>

      {missingText && <p id={`${id}-missing`} role="status" className="text-sm text-amber-signal">{missingText}</p>}
      {problem && (
        <p role="alert" className="text-sm text-red-signal">
          {t(`problem.${problem.kind}`)} {problem.kind === "failed" && <bdi>{problem.detail}</bdi>}
        </p>
      )}

      <div className="flex flex-col gap-2 sm:flex-row sm:flex-wrap">
        <Button
          tone="primary"
          className={inactive}
          aria-disabled={busy || missing !== null}
          aria-describedby={missingText ? `${id}-missing` : undefined}
          onClick={() => void save(true)}
        >
          {t("action.send")}
        </Button>
        {draft && (
          <Button
            className={inactive}
            aria-disabled={busy || limit !== null}
            aria-describedby={limit ? `${id}-missing` : undefined}
            onClick={() => void save(false)}
          >{t("action.saveDraft")}</Button>
        )}
        <Button className={inactive} aria-disabled={busy} onClick={onClose}>{t("action.close")}</Button>
      </div>
    </section>
  );
}
