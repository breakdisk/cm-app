import { NextRequest, NextResponse } from "next/server";
import { previewInvitation } from "@/lib/identity-client";

/** What the join page may show about a link. The invitation's id stays on the server. */
export async function POST(req: NextRequest) {
  const { token } = ((await req.json().catch(() => null)) ?? {}) as { token?: unknown };
  if (typeof token !== "string" || !token || token.length > 512) {
    return NextResponse.json({ error: "Unknown invitation" }, { status: 404 });
  }
  try {
    const found = await previewInvitation(token);
    if (!found) return NextResponse.json({ error: "Unknown invitation" }, { status: 404 });
    const { company, role, email_hint, store_name, state } = found;
    return NextResponse.json({ company, role, email_hint, store_name, state });
  } catch (err) {
    console.error("[invitations] preview failed", err instanceof Error ? err.message : err);
    return NextResponse.json({ error: "Service temporarily unavailable" }, { status: 502 });
  }
}
