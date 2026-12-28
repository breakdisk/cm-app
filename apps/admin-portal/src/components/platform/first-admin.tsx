"use client";
/** A company without an admin: the warning, and an owner's invitation for the first one. */
import { useEffect, useRef, useState, type ReactNode } from "react";
import { useLocale, useTranslations } from "next-intl";
import { ConfirmDialog, Dialog, button, field } from "@/components/dialog";
import { CopyButton } from "@/components/invite-link";
import { ReasonDialog } from "@/components/platform/reason-dialog";
import { usePlatform, useRefusalText } from "@/components/platform/session";
import { GlassCard } from "@/components/ui/glass-card";
import { PlatformRefusal, platformApi, type CompanyDetail, type IssuedAdminInvitation } from "@/lib/api/platform";
import { adminHelp, adminInviteText, utcTime } from "@/lib/platform/view";
import { joinLink } from "@/lib/team/view";

const label = "block text-xs font-medium text-white/60";
const CODES = ["HAS_ADMIN", "PLATFORM_STAFF", "EMAIL_TAKEN", "ALREADY_INVITED"] as const;
// Addresses keep their own direction inside a right-to-left line.
const v = (chunks: ReactNode) => <bdi>{chunks}</bdi>;

type Open =
  | { kind: "invite" }
  | { kind: "renew" | "cancel"; email: string }
  | { kind: "link"; issued: IssuedAdminInvitation };

export function FirstAdmin({ company, onReload }: { company: CompanyDetail; onReload: () => Promise<CompanyDetail> }) {
  const t = useTranslations("platform");
  const locale = useLocale() === "ar" ? "ar" : "en-GB";
  const refusal = useRefusalText();
  const { me, reloadMe } = usePlatform();
  // The token lives here only, until the link dialog is closed.
  const [open, setOpen] = useState<Open | null>(null);
  const card = useRef<HTMLDivElement>(null);
  const used = useRef(false);
  const help = adminHelp(company, me.level);
  const invitation = help === "pending" ? company.admin_invitation : null;

  // A change can remove the button a dialog gave the focus back to.
  useEffect(() => {
    if (open || !used.current || document.activeElement !== document.body) return;
    used.current = false;
    (card.current?.querySelector("button") ?? document.querySelector<HTMLElement>("main a[href]"))?.focus();
  });

  const show = (next: Open) => { used.current = true; setOpen(next); };
  const close = () => setOpen(null);
  // The change is saved; a failed reload only leaves the page behind.
  const reload = () => onReload().catch(() => null);

  async function send<T>(request: () => Promise<T>): Promise<T> {
    try {
      return await request();
    } catch (e) {
      const known = e instanceof PlatformRefusal ? e : null;
      if (known?.kind === "owner_only") reloadMe();
      // Somebody else changed the company or its invitation.
      const fresh = known?.kind === "conflict" || known?.kind === "not_found" ? await reload() : null;
      if (known?.code === "WRONG_STATE" && fresh) {
        throw new Error(t("errors.companyChanged", { state: t(`state.${fresh.state}`) }));
      }
      const code = CODES.find((c) => c === known?.code);
      throw new Error(code ? t(`admin.${code}`) : refusal(e));
    }
  }

  function dialog() {
    if (!open) return null;
    if (open.kind === "invite") {
      return (
        <InviteForm
          company={company.name}
          onClose={close}
          onSubmit={async (body) => {
            const issued = await send(() => platformApi.inviteAdmin(company.id, body));
            setOpen({ kind: "link", issued });
          }}
        />
      );
    }
    if (open.kind === "link") {
      const done = () => { close(); void reload(); };
      return <LinkDialog issued={open.issued} company={company.name} onClose={done} />;
    }
    const renewing = open.kind === "renew";
    return (
      <ConfirmDialog
        key={open.kind}
        title={t(renewing ? "admin.newLink" : "admin.cancel")}
        body={renewing ? t("admin.newLinkBody") : t.rich("admin.cancelBody", { email: open.email, v })}
        confirmLabel={t(renewing ? "admin.newLink" : "admin.cancel")}
        danger={!renewing}
        backLabel={t("cancel")}
        workingLabel={t("working")}
        closeLabel={t("close")}
        onClose={close}
        onConfirm={async () => {
          if (renewing) {
            const issued = await send(() => platformApi.renewAdminInvitation(company.id));
            setOpen({ kind: "link", issued });
          } else {
            await send(() => platformApi.cancelAdminInvitation(company.id));
            await reload();
            close();
          }
        }}
      />
    );
  }

  return (
    <>
      {help !== "none" && (
        <GlassCard>
          <div ref={card} className="space-y-3 text-sm">
            <p className="text-amber-signal">{t("admin.missing")}</p>
            {invitation && (
              <p className="break-words text-white/70">
                {invitation.state === "open"
                  ? t.rich("admin.pending", { email: invitation.email, when: utcTime(invitation.expires_at, locale), v })
                  : t.rich(invitation.state === "expired" ? "admin.expired" : "admin.void", { email: invitation.email, v })}
              </p>
            )}
            {help === "invite" && (
              <button type="button" className={`${button.primary} w-full sm:w-auto`} onClick={() => show({ kind: "invite" })}>
                {t("admin.invite")}
              </button>
            )}
            {invitation && me.level === "owner" && (
              <div className="flex flex-col gap-2 sm:flex-row sm:flex-wrap">
                {invitation.state !== "cancelled" && (
                  <button type="button" className={button.primary} onClick={() => show({ kind: "renew", email: invitation.email })}>
                    {t("admin.newLink")}
                  </button>
                )}
                <button type="button" className={button.danger} onClick={() => show({ kind: "cancel", email: invitation.email })}>
                  {t("admin.cancel")}
                </button>
              </div>
            )}
          </div>
        </GlassCard>
      )}
      {dialog()}
    </>
  );
}

function InviteForm({
  company, onSubmit, onClose,
}: {
  company: string;
  onSubmit: (body: { email: string; first_name: string; last_name: string; reason: string }) => Promise<void>;
  onClose: () => void;
}) {
  const t = useTranslations("platform");
  const [first, setFirst] = useState("");
  const [last, setLast] = useState("");
  const [email, setEmail] = useState("");

  return (
    <ReasonDialog
      title={t("actions.heading", { action: t("admin.invite"), name: company })}
      reasonNote={t("actions.internal")}
      submitLabel={t("admin.invite")}
      valid={!!(first.trim() && last.trim() && email.trim())}
      onSubmit={(reason) =>
        onSubmit({ email: email.trim(), first_name: first.trim(), last_name: last.trim(), reason })}
      onClose={onClose}
    >
      <label className={label}>
        {t("admin.firstName")}
        <input className={field} required maxLength={100} autoComplete="off" value={first} onChange={(e) => setFirst(e.target.value)} />
      </label>
      <label className={label}>
        {t("admin.lastName")}
        <input className={field} required maxLength={100} autoComplete="off" value={last} onChange={(e) => setLast(e.target.value)} />
      </label>
      <div>
        <label className={label}>
          {t("admin.email")}
          <input className={field} type="email" required dir="ltr" autoComplete="off" value={email} onChange={(e) => setEmail(e.target.value)} />
        </label>
        <p className="mt-1 text-xs text-white/50">{t("admin.hint")}</p>
      </div>
    </ReasonDialog>
  );
}

function LinkDialog({ issued, company, onClose }: { issued: IssuedAdminInvitation; company: string; onClose: () => void }) {
  const t = useTranslations("platform");
  const { invitation, token } = issued;
  const link = joinLink(window.location.origin, token);
  const message = adminInviteText({ firstName: invitation.first_name, company, email: invitation.email, link });
  const copy = { copiedLabel: t("copied"), failedLabel: t("copyFailed") };

  return (
    <Dialog title={t.rich("admin.linkTitle", { email: invitation.email, v })} onClose={onClose} closeLabel={t("close")}>
      <div className="space-y-4 text-sm text-white/70">
        <p>{t("admin.linkOnce")}</p>
        <input
          className={field}
          aria-label={t("admin.copyLink")}
          readOnly
          dir="ltr"
          value={link}
          onFocus={(e) => e.target.select()}
        />
        <div className="flex flex-wrap items-center gap-2">
          <CopyButton text={link} label={t("admin.copyLink")} {...copy} />
        </div>
        <label className={label}>
          {t("actions.readyTitle")}
          <textarea className={`${field} py-2`} readOnly rows={5} dir="ltr" value={message} onFocus={(e) => e.target.select()} />
        </label>
        <div className="flex flex-wrap items-center gap-2">
          <CopyButton text={message} label={t("actions.copy")} {...copy} />
        </div>
        <div className="flex justify-end">
          <button type="button" className={button.plain} onClick={onClose}>{t("close")}</button>
        </div>
      </div>
    </Dialog>
  );
}
