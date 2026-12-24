"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type MemberRole, type Store } from "@/lib/api/stores";
import type { TenantUser } from "@/lib/api/identity";
import { memberRefusalKey } from "@/lib/stores/refusals";
import { ErrorNote, Field, btn, inputCls, useSubmit } from "./ui";

const ROLES: MemberRole[] = ["store_manager", "store_clerk", "store_rider"];
/** The platform role a user must hold to be linked. */
const HELD: Record<MemberRole, string> = { store_manager: "store_manager", store_clerk: "store_clerk", store_rider: "driver" };

/** Removing a manager or clerk takes the role away until they are linked again,
 *  so someone holding no role is offered too; the server refuses the rest. */
export function linkableUsers(users: TenantUser[], role: MemberRole) {
  return users.filter(
    (u) => u.is_active && (u.roles.includes(HELD[role]) || (role !== "store_rider" && u.roles.length === 0)),
  );
}

export function LinkMember({ store, users, onLinked }: { store: Store; users?: TenantUser[]; onLinked: () => void }) {
  const t = useTranslations("stores");
  const [role, setRole] = useState<MemberRole>("store_manager");
  const [userId, setUserId] = useState("");
  const [done, setDone] = useState(false);
  const { run, busy, failure } = useSubmit(async () => {
    setDone(false);
    await createStoresApi().linkMember(store.carrier_id, userId.trim(), role);
    setUserId("");
    setDone(true);
    onLinked();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    if (userId.trim()) void run();
  }

  const eligible = users && linkableUsers(users, role);

  return (
    <form onSubmit={submit} className="space-y-3">
      <h3 className="text-sm font-semibold text-white">{t("linkTitle")}</h3>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label={t("roleLabel")}>
          <select className={inputCls} value={role} onChange={(e) => { setRole(e.target.value as MemberRole); setUserId(""); }}>
            {ROLES.map((r) => <option key={r} value={r}>{t(`role.${r}`)}</option>)}
          </select>
        </Field>
        {eligible ? (
          <Field label={t("user")} hint={eligible.length === 0 ? t("noEligibleUsers") : undefined}>
            <select className={inputCls} value={userId} onChange={(e) => setUserId(e.target.value)} required>
              <option value="">{t("choose")}</option>
              {eligible.map((u) => <option key={u.id} value={u.id}>{`${u.first_name} ${u.last_name} (${u.email})`}</option>)}
            </select>
          </Field>
        ) : (
          <Field label={t("userId")}>
            <input className={inputCls} dir="ltr" value={userId} onChange={(e) => setUserId(e.target.value)} required />
          </Field>
        )}
      </div>
      {done && <p role="status" className="text-sm text-green-signal">{t("linked")}</p>}
      <ErrorNote failure={failure} messageKey={failure ? memberRefusalKey(failure) : undefined} />
      <button type="submit" className={btn.secondary} disabled={busy || !userId.trim()}>{t("link")}</button>
    </form>
  );
}
