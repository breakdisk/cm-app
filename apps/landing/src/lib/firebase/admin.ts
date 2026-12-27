import { initializeApp, getApps, cert, type App } from "firebase-admin/app";
import { getAuth } from "firebase-admin/auth";

function getAdminApp(): App {
  if (getApps().length) return getApps()[0];
  const serviceAccount = JSON.parse(
    Buffer.from(process.env.FIREBASE_SERVICE_ACCOUNT_JSON!, "base64").toString("utf8")
  );
  return initializeApp({ credential: cert(serviceAccount) });
}

export interface SessionPayload {
  uid:     string;
  email:   string | undefined;
  emailVerified: boolean;
  role:    string | undefined;
  /** How the person signed in, e.g. "google.com". */
  provider?: string;
  expired: boolean;
}

/**
 * Verifies a Firebase ID token from the __session cookie.
 * Returns SessionPayload on success, null on hard failure.
 * Sets expired=true if the token is expired (vs invalid).
 */
export async function verifySession(token: string): Promise<SessionPayload | null> {
  try {
    const decoded = await getAuth(getAdminApp()).verifyIdToken(token);
    return {
      uid:     decoded.uid,
      email:   decoded.email,
      emailVerified: decoded.email_verified === true,
      role:    decoded["role"] as string | undefined,
      provider: decoded.firebase?.sign_in_provider,
      expired: false,
    };
  } catch (err: any) {
    if (err?.code === "auth/id-token-expired") {
      return { uid: "", email: undefined, emailVerified: false, role: undefined, expired: true };
    }
    return null;
  }
}
