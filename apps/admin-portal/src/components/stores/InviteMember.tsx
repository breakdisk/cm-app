"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type MemberRole, type Store } from "@/lib/api/stores";
import { createIdentityApi } from "@/lib/api/identity";
import { createDriversApi } from "@/lib/api/drivers";
import { memberRefusalKey } from "@/lib/stores/refusals";
import { ErrorNote, Field, btn, inputCls, useSubmit } from "./ui";

/** A one-person shop holds both store roles and is linked once, as manager. */
const CHOICES = {
  store_manager: { roles: ["store_manager"], member: "store_manager" },
  store_clerk: { roles: ["store_clerk"], member: "store_clerk" },
  manager_clerk: { roles: ["store_manager", "store_clerk"], member: "store_manager" },
  store_rider: { roles: ["driver"], member: "store_rider" },
} satisfies Record<string, { roles: string[]; member: MemberRole }>;

type Choice = keyof typeof CHOICES;

export function InviteMember({ store, canInviteRider, onLinked }: { store: Store; canInviteRider: boolean; onLinked: () => void }) {
  const t = useTranslations("stores");
  const [choice, setChoice] = useState<Choice>("store_manager");
  const [email, setEmail] = useState("");
  const [first, setFirst] = useState("");
  const [last, setLast] = useState("");
  const [phone, setPhone] = useState("");
  const [done, setDone] = useState<string | null>(null);
  const rider = choice === "store_rider";
  const complete = email.trim() && first.trim() && last.trim() && (!rider || phone.trim());

  // Invite, driver record, link: each is safe to repeat, so a failed step is
  // finished by pressing the button again.
  const { run, busy, failure } = useSubmit(async () => {
    setDone(null);
    const { roles, member } = CHOICES[choice];
    const person = { email: email.trim().toLowerCase(), first_name: first.trim(), last_name: last.trim() };
    const invited = await createIdentityApi().inviteUser({ ...person, roles, phone_number: rider ? phone.trim() : undefined });
    const userId = invited.data.user_id;
    if (rider) {
      await createDriversApi().registerDriver({
        user_id: userId,
        first_name: person.first_name,
        last_name: person.last_name,
        phone: phone.trim(),
      });
    }
    await createStoresApi().linkMember(store.carrier_id, userId, member);
    setDone(person.email);
    setEmail("");
    setFirst("");
    setLast("");
    setPhone("");
    onLinked();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    if (complete) void run();
  }

  return (
    <form onSubmit={submit} className="space-y-3">
      <h3 className="text-sm font-semibold text-white">{t("inviteTitle")}</h3>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label={t("roleLabel")} className="sm:col-span-2">
          <select className={inputCls} value={choice} onChange={(e) => setChoice(e.target.value as Choice)}>
            {(Object.keys(CHOICES) as Choice[])
              .filter((c) => c !== "store_rider" || canInviteRider)
              .map((c) => <option key={c} value={c}>{t(`role.${c}`)}</option>)}
          </select>
        </Field>
        <Field label={t("firstName")}>
          <input className={inputCls} value={first} onChange={(e) => setFirst(e.target.value)} required />
        </Field>
        <Field label={t("lastName")}>
          <input className={inputCls} value={last} onChange={(e) => setLast(e.target.value)} required />
        </Field>
        <Field label={t("inviteEmail")} hint={rider ? undefined : t("inviteEmailHint")} className="sm:col-span-2">
          <input className={inputCls} type="email" dir="ltr" value={email} onChange={(e) => setEmail(e.target.value)} required />
        </Field>
        {rider && (
          <Field label={t("riderPhone")} hint={t("riderPhoneHint")} className="sm:col-span-2">
            <input className={inputCls} type="tel" dir="ltr" value={phone} onChange={(e) => setPhone(e.target.value)} required />
          </Field>
        )}
      </div>
      {done && <p role="status" className="break-words text-sm text-green-signal">{t("invited", { email: done })}</p>}
      <ErrorNote failure={failure} messageKey={failure ? memberRefusalKey(failure) : undefined} />
      <button type="submit" className={btn.primary} disabled={busy || !complete}>{t("inviteAndLink")}</button>
    </form>
  );
}
