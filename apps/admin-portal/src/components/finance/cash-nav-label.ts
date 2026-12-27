import { useTranslations } from "next-intl";

import { CASH_PATH } from "@/lib/nav/menu";

export { CASH_PATH };

/** The translated name of the cash screen, for the sidebar and page title. */
export function useCashNavLabel(): string {
  return useTranslations("cash")("nav");
}
