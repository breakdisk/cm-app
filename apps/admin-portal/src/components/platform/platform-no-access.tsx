"use client";
/** The refusal in the platform area, in the page's language. */
import type { ReactNode } from "react";
import { useTranslations } from "next-intl";
import { NoAccess } from "@/components/no-access";

export function PlatformNoAccess({
  unchecked = false, ownerOnly = false, action,
}: {
  unchecked?: boolean;
  /** Refused a platform person who is not an owner. */
  ownerOnly?: boolean;
  action?: ReactNode;
}) {
  const t = useTranslations("platform.noAccess");
  return (
    <NoAccess
      unchecked={unchecked}
      title={t(unchecked ? "uncheckedTitle" : "title")}
      hint={t(unchecked ? "uncheckedHint" : ownerOnly ? "ownerHint" : "hint")}
      action={action}
    />
  );
}
