import { NextRequest, NextResponse } from "next/server";
import { applicationView, standingOf } from "@/lib/application";
import { isApplicantToken, renewSession, withSession } from "@/lib/company-session";
import { getOwnCompany, IdentityError } from "@/lib/identity-client";
import { clearAllAuthCookies, COOKIE_LOS_ACCESS, setLosCookies } from "@/lib/los-cookies";

/** The caller's own company. GET renews an expired session; POST always renews. */
async function answer(req: NextRequest, renew: boolean) {
  try {
    const read = await withSession(req, getOwnCompany, renew);
    const company = read.value;
    let tokens = read.tokens;
    const standing = standingOf(company);
    // Approved since the token was issued: the portal needs a new one.
    if (!tokens && applicationView(standing) === "open" && isApplicantToken(req.cookies.get(COOKIE_LOS_ACCESS)?.value ?? "")) {
      tokens = await renewSession(req);
    }
    const { name, currency, region } = company;
    const res = NextResponse.json({ name, currency, region, standing });
    if (tokens) setLosCookies(res, tokens);
    return res;
  } catch (err) {
    const status = err instanceof IdentityError ? err.status : 502;
    console.warn("[company] could not read the company", status, err instanceof IdentityError ? err.code : err);
    const error = "Could not read your company";
    // A platform session is good, only not for this page: its cookies stay.
    if (status === 403) return NextResponse.json({ error, code: "NOT_COMPANY" }, { status });
    if (status !== 401) return NextResponse.json({ error }, { status: 502 });
    const code = err instanceof IdentityError && err.code === "NO_SESSION" ? "NO_SESSION" : "SESSION_ENDED";
    const res = NextResponse.json({ error, code }, { status });
    clearAllAuthCookies(res);
    return res;
  }
}

export const GET = (req: NextRequest) => answer(req, false);
export const POST = (req: NextRequest) => answer(req, true);
