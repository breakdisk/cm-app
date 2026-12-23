import { NextResponse } from "next/server";
import { clearAllAuthCookies } from "@/lib/los-cookies";

export async function POST() {
  const baseUrl =
    process.env.NODE_ENV === "production"
      ? "https://os.cargomarket.net"
      : "http://localhost:3004";

  // 303 so the browser follows a form POST with a GET; the default 307 would POST again.
  const res = NextResponse.redirect(new URL("/", baseUrl), 303);
  clearAllAuthCookies(res);
  return res;
}
