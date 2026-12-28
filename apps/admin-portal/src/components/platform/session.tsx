"use client";
/** Who is signed in to the platform area, and the words for a refusal. */
import { createContext, useCallback, useContext } from "react";
import { useTranslations } from "next-intl";
import { PlatformRefusal, type Me } from "@/lib/api/platform";

export const PlatformContext = createContext<{ me: Me; reloadMe: () => void } | null>(null);

export function usePlatform() {
  const value = useContext(PlatformContext);
  if (!value) throw new Error("usePlatform needs the platform layout");
  return value;
}

/** Never the server's own message: it can name internal codes. */
export function useRefusalText() {
  const t = useTranslations("platform.errors");
  return useCallback(
    (e: unknown) => t(e instanceof PlatformRefusal ? e.kind : "general"),
    [t],
  );
}
