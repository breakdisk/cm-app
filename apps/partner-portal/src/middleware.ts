import { NextRequest, NextResponse } from "next/server";
import { permissionsFromToken, redirectFor } from "@/lib/auth/session";

const PUBLIC_PATHS = ["/login", "/api/", "/verify-email", "/reset-password"];

function isPublic(pathname: string): boolean {
  return PUBLIC_PATHS.some((p) => pathname.startsWith(p));
}

export function middleware(req: NextRequest) {
  const { pathname } = req.nextUrl;
  if (isPublic(pathname)) return NextResponse.next();

  const token = req.cookies.get("__los_at");
  if (!token) {
    // The root has always been served to a signed-out visitor.
    if (pathname === "/") return NextResponse.next();

    const loginUrl = new URL("/login", req.url);
    loginUrl.searchParams.set("role", "partner");
    loginUrl.searchParams.set("returnTo", pathname);
    return NextResponse.redirect(loginUrl);
  }

  // Store staff and partner users each get their own screens only.
  const target = redirectFor(permissionsFromToken(token.value), pathname);
  if (target) {
    const url = req.nextUrl.clone();
    url.pathname = target;
    url.search = "";
    return NextResponse.redirect(url);
  }

  return NextResponse.next();
}

export const config = {
  // "/" is listed because the pattern alone misses the base path's own root.
  matcher: ["/", "/((?!_next/static|_next/image|favicon.ico).*)"],
};
