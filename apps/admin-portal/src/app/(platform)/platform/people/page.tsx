"use client";
/** The people of CargoMarket who may use this area. Owners only. */
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { useLocale, useTranslations } from "next-intl";
import { ConfirmDialog, button, field } from "@/components/dialog";
import { PlatformNoAccess } from "@/components/platform/platform-no-access";
import { usePlatform, useRefusalText } from "@/components/platform/session";
import { GlassCard } from "@/components/ui/glass-card";
import { NeonBadge } from "@/components/ui/neon-badge";
import { PlatformRefusal, platformApi, type Person } from "@/lib/api/platform";
import { utcTime, type Level } from "@/lib/platform/view";

const LEVELS: Level[] = ["reviewer", "owner"];
const label = "block text-xs font-medium text-white/60";

export default function PeoplePage() {
  const { me } = usePlatform();
  return me.level === "owner" ? <People /> : <PlatformNoAccess ownerOnly />;
}

function People() {
  const t = useTranslations("platform");
  const refusal = useRefusalText();
  const { me, reloadMe } = usePlatform();
  const [people, setPeople] = useState<Person[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [email, setEmail] = useState("");
  const [level, setLevel] = useState<Level>("reviewer");
  const [removing, setRemoving] = useState<Person | null>(null);
  const [removals, setRemovals] = useState(0);
  const heading = useRef<HTMLHeadingElement>(null);
  // The removed person's button, which opened the dialog, is gone.
  useEffect(() => { if (removals) heading.current?.focus(); }, [removals]);

  const load = useCallback(
    () => platformApi.staff().then(setPeople).catch((e) => setError(refusal(e))),
    [refusal],
  );
  useEffect(() => { void load(); }, [load]);

  /** A 409 means one thing on each route, so each caller says which. */
  function words(e: unknown, conflict: string): string {
    if (!(e instanceof PlatformRefusal)) return refusal(e);
    if (e.kind === "owner_only") reloadMe();
    return e.kind === "conflict" ? conflict : refusal(e);
  }

  async function change(person: Person, to: Level, active: boolean) {
    await platformApi.changeStaff(person.id, to, active).catch((e) => {
      throw new Error(words(e, t("people.lastOwner")));
    });
    if (person.id === me.id) reloadMe();
    await load();
  }

  /** False when it was refused. */
  async function run(action: () => Promise<void>): Promise<boolean> {
    setBusy(true);
    setError(null);
    try {
      await action();
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : t("errors.general"));
      return false;
    } finally {
      setBusy(false);
    }
  }

  function add(e: FormEvent) {
    e.preventDefault();
    if (busy) return;
    void run(async () => {
      await platformApi.addStaff(email.trim().toLowerCase(), level).catch((err) => {
        throw new Error(words(err, t("people.already")));
      });
      setEmail("");
      await load();
    });
  }

  const owners = people?.filter((p) => p.active && p.level === "owner").length;

  return (
    <div className="space-y-4">
      <h1 ref={heading} tabIndex={-1} className="font-heading text-xl font-semibold text-white">{t("people.title")}</h1>
      <p className="text-sm text-white/50">{t("people.intro")}</p>
      {owners === 1 && <p role="status" className="text-sm text-amber-signal">{t("people.oneOwner")}</p>}
      <p className="text-sm text-white/50">{t("people.firstSignIn")}</p>

      <GlassCard>
        <form onSubmit={add} className="flex flex-col gap-3 sm:flex-row sm:items-end">
          <label className={`${label} flex-1`}>
            {t("people.email")}
            <input className={field} type="email" required dir="ltr" value={email} onChange={(e) => setEmail(e.target.value)} />
          </label>
          <label className={label}>
            {t("people.level")}
            <select className={`${field} sm:w-40`} value={level} onChange={(e) => setLevel(e.target.value as Level)}>
              {LEVELS.map((l) => <option key={l} value={l}>{t(`people.${l}`)}</option>)}
            </select>
          </label>
          <button type="submit" className={button.primary} disabled={busy}>{t(busy ? "working" : "people.add")}</button>
        </form>
      </GlassCard>

      {error && <p role="alert" className="text-sm text-red-signal">{error}</p>}
      {people === null && !error && <p role="status" className="text-sm text-white/40">{t("loading")}</p>}

      {people && (
        <GlassCard padding="none">
          <ul className="divide-y divide-white/[0.06]">
            {people.map((p) => (
              <PersonRow
                key={p.id}
                person={p}
                mine={p.id === me.id}
                busy={busy}
                onSave={(to) => run(() => change(p, to, true))}
                onRemove={() => setRemoving(p)}
              />
            ))}
          </ul>
        </GlassCard>
      )}

      {removing && (
        <ConfirmDialog
          title={t("people.removeTitle", { email: removing.email })}
          body={t("people.removeBody")}
          confirmLabel={t("people.remove")}
          danger
          backLabel={t("cancel")}
          workingLabel={t("working")}
          closeLabel={t("close")}
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await change(removing, removing.level, false);
            setRemoving(null);
            setRemovals((n) => n + 1);
          }}
        />
      )}
    </div>
  );
}

function PersonRow({
  person, mine, busy, onSave, onRemove,
}: {
  person: Person;
  mine: boolean;
  busy: boolean;
  onSave: (level: Level) => Promise<boolean>;
  onRemove: () => void;
}) {
  const t = useTranslations("platform");
  const locale = useLocale() === "ar" ? "ar" : "en-GB";
  const [level, setLevel] = useState<Level>(person.level);
  useEffect(() => setLevel(person.level), [person.level]);

  return (
    <li className="flex flex-col gap-3 p-4 lg:flex-row lg:items-center lg:justify-between">
      <div className="min-w-0">
        <p className="flex flex-wrap items-center gap-2 text-sm font-medium text-white">
          <span className="min-w-0 break-all">{person.email}</span>
          {!person.active && <NeonBadge variant="muted">{t("people.removed")}</NeonBadge>}
          {mine && <span className="text-xs text-white/40">{t("people.you")}</span>}
        </p>
        <p className="text-xs text-white/40">
          {t(`people.${person.level}`)} ·{" "}
          {person.last_login_at
            ? t("people.lastSignIn", { when: utcTime(person.last_login_at, locale) })
            : t("people.never")}
        </p>
      </div>
      {person.active ? (
        <div className="flex flex-wrap items-center gap-2">
          <select
            className={`${field} mt-0 w-full sm:w-40`}
            aria-label={t("people.levelOf", { email: person.email })}
            value={level}
            onChange={(e) => setLevel(e.target.value as Level)}
          >
            {LEVELS.map((l) => <option key={l} value={l}>{t(`people.${l}`)}</option>)}
          </select>
          {level !== person.level && (
            <button type="button" className={button.primary} disabled={busy} onClick={() => void onSave(level).then((ok) => { if (!ok) setLevel(person.level); })}>{t("people.save")}</button>
          )}
          <button type="button" className={button.danger} disabled={busy} onClick={onRemove}>{t("people.remove")}</button>
        </div>
      ) : (
        <button type="button" className={button.plain} disabled={busy} onClick={() => void onSave(person.level)}>{t("people.addBack")}</button>
      )}
    </li>
  );
}
