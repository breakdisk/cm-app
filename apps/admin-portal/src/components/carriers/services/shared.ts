/** Small things the service screens share. */
import { useLocale, useTranslations } from "next-intl";
import type { BadgeVariant } from "@/components/ui/neon-badge";
import { cn } from "@/lib/design-system/cn";
import type { DocumentState, ServiceDocument, ServiceState } from "@/lib/api/partner-services";

/** Codes with a name in the messages; any other uses the server's name. */
const KNOWN = [
  "UAE_PARTNER_TRADE_LICENSE", "UAE_PARTNER_GOODS_INSURANCE", "UAE_PARTNER_TRANSPORT_LICENSE",
  "PH_PARTNER_BUSINESS_REGISTRATION", "PH_PARTNER_GOODS_INSURANCE", "PH_PARTNER_TRANSPORT_LICENSE",
  "PH_PARTNER_FORWARDER_ACCREDITATION",
];

export const STATE_TONE: Record<ServiceState, BadgeVariant> = {
  not_offered: "muted", draft: "muted", waiting: "cyan", open: "green",
  sent_back: "amber", paused: "muted", stopped: "red", expired: "red",
};

export const DOCUMENT_TONE: Record<DocumentState, BadgeVariant> = {
  missing: "amber", waiting: "cyan", approved: "green", rejected: "red", expired: "red", unknown: "muted",
};

/** Letter spacing and a mono face break the joined letters of Arabic. */
export const badgeClass = (tone: BadgeVariant) =>
  cn("rtl:font-sans rtl:text-xs rtl:tracking-normal", tone === "muted" && "text-white/70");

export const FOCUS = "focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon rounded";

/** A button that stays focusable while it may not be pressed. */
export const OFF = "aria-disabled:cursor-not-allowed aria-disabled:opacity-40";

export function useDay() {
  const locale = useLocale();
  const format = new Intl.DateTimeFormat(locale, { day: "numeric", month: "short", year: "numeric", timeZone: "UTC" });
  return (value: string) => {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : format.format(date);
  };
}

export function useDocumentName() {
  const t = useTranslations("partnerServices.documents");
  return (doc: Pick<ServiceDocument, "code" | "name">) => (KNOWN.includes(doc.code) ? t(doc.code) : doc.name);
}
