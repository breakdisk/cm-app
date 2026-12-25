"use client";
import { useEffect, useState } from "react";
import { getAccessToken } from "@/lib/auth/auth-fetch";
import { fmtCurrency } from "@/lib/data/currencies";

/** The company currency named by the login token, else PHP. Decoded only, never verified. */
export function currencyFromToken(token: string | null | undefined): string {
  try {
    const b64 = (token?.split(".")[1] ?? "").replace(/-/g, "+").replace(/_/g, "/");
    const claims = JSON.parse(atob(b64.padEnd(Math.ceil(b64.length / 4) * 4, "="))) as { currency?: unknown };
    return typeof claims.currency === "string" && /^[A-Z]{3}$/.test(claims.currency) ? claims.currency : "PHP";
  } catch {
    return "PHP";
  }
}

export function useCompanyCurrency() {
  const [code, setCode] = useState("PHP");
  useEffect(() => {
    getAccessToken().then((t) => setCode(currencyFromToken(t))).catch(() => {});
  }, []);
  return { code, format: (cents: number) => fmtCurrency(cents / 100, code) };
}
