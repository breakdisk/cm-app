import { useTranslations } from "next-intl";

export const CASH_PATH = "/finance/cash";

/** The translated name of the cash screen, for the sidebar and page title. */
export function useCashNavLabel(): string {
  return useTranslations("cash")("nav");
}
