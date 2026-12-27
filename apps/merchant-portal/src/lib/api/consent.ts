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

export async function stopOffers(contact: Contact): Promise<void> {
  await createApiClient().post("/v1/engagement/consent/stop", known(contact));
}
