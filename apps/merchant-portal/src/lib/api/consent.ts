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
 *  the email is stopped alone, and `phoneLeftOut` says so. */
export async function stopOffers({ phone, email }: Contact): Promise<{ phoneLeftOut: boolean }> {
  const phoneLeftOut = !!email && !!phone && !phone.trim().startsWith("+");
  await createApiClient().post("/v1/engagement/consent/stop", known({ phone: phoneLeftOut ? null : phone, email }));
  return { phoneLeftOut };
}
