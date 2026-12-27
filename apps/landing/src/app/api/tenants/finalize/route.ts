import { NextRequest, NextResponse } from "next/server";
import {
  finalizeTenantSelf,
  refreshLosToken,
  IdentityError,
} from "@/lib/identity-client";
import { finalizeSentence } from "@/lib/application";
import { withSession } from "@/lib/company-session";
import {
  COOKIE_LOS_REFRESH,
  setLosCookies,
} from "@/lib/los-cookies";

/**
 * Draft-tenant onboarding exit.
 *
 * Sends the application: the tenant becomes `active`, or stays `draft` while it
 * is reviewed. Then immediately re-refreshes the LogisticOS JWT pair so the new cookies carry the full
 * role-based permission set (and `onboarding=false`). Portals can then use
 * those cookies directly without a second round trip.
 */
export async function POST(req: NextRequest) {
  const refresh = req.cookies.get(COOKIE_LOS_REFRESH)?.value;

  if (!refresh) {
    return NextResponse.json(
      { error: "Not authenticated", code: "NO_SESSION" },
      { status: 401 },
    );
  }

  let body: unknown;
  try {
    body = await req.json();
  } catch {
    return NextResponse.json(
      { error: "Invalid JSON body", code: "BAD_REQUEST" },
      { status: 400 },
    );
  }

  const { business_name, currency, region } = (body ?? {}) as Record<
    string,
    string | undefined
  >;
  if (!business_name || !currency || !region) {
    return NextResponse.json(
      { error: "business_name, currency, region are required", code: "BAD_REQUEST" },
      { status: 400 },
    );
  }

  try {
    // The form may be filled in for longer than an access token lasts.
    const { value: tenant, tokens } = await withSession(req, (access) =>
      finalizeTenantSelf(access, { business_name, currency, region }),
    );
    // The application is saved by now: a failed renewal must not report it as unsent.
    const refreshed = await refreshLosToken(tokens?.refresh_token ?? refresh).catch((err) => {
      console.warn("[tenants/finalize] could not renew after sending", err instanceof IdentityError ? err.code : err);
      return tokens;
    });

    const res = NextResponse.json({
      ok:     true,
      tenant: { id: tenant.tenant_id, slug: tenant.slug, status: tenant.status },
    });
    if (refreshed) setLosCookies(res, refreshed);
    return res;
  } catch (err) {
    const status = err instanceof IdentityError ? err.status : 502;
    const code   = err instanceof IdentityError ? err.code   : "FINALIZE_FAILED";
    console.warn("[tenants/finalize] identity call failed", status, code);
    return NextResponse.json(
      { error: finalizeSentence(status), code },
      { status: status === 500 ? 502 : status },
    );
  }
}
