/** Marketing consent kept by engagement. Staff can read it and stop it, never give it. */
import { createApiClient } from "./client";

export interface Consent {
  granted: boolean;
  at: string | null;
}

export interface Contact {
  phone?: string | null;
  email?: string | null;
}

/** The contacts the profile holds, phone first; empty ones left out. */
function known({ phone, email }: Contact) {
  return { ...(phone ? { phone } : {}), ...(email ? { email } : {}) };
}

export async function getConsent(contact: Contact): Promise<Consent> {
  const params = new URLSearchParams(known(contact));
  const { data } = await createApiClient().get<{ data: Consent }>(`/v1/engagement/consent?${params}`);
  return data.data;
}

/** Engagement refuses a phone without its country code. With an email beside it,
 *  the email's no holds back every message to this customer. */
export async function stopOffers({ phone, email }: Contact): Promise<void> {
  const usable = email && !phone?.trim().startsWith("+") ? null : phone;
  await createApiClient().post("/v1/engagement/consent/stop", known({ phone: usable, email }));
}
