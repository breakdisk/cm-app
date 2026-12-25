import type { BalikbayanRates } from "@/lib/api/balikbayan-rates";

type Priced = Pick<
  BalikbayanRates,
  "sea_cargo" | "air_cargo_zones" | "air_cargo_fixed" | "ph_delivery_zones" | "ph_delivery_currency" | "packing"
>;

/** Orders are billed in AED for an AED company, otherwise in PHP. */
const billingCurrency = (company: string) => (company === "AED" ? "AED" : "PHP");

/** The parts of a box card that customers are priced from and that are in another currency. */
export function otherCurrencyParts(rates: Priced, company: string): string[] {
  const own = billingCurrency(company);
  const fixed = rates.air_cargo_fixed;
  const hasFee = fixed.awb_fee_usd > 0 || fixed.thc_usd > 0 || fixed.customs_clearance_usd > 0;
  const air = rates.air_cargo_zones.some((z) => z.currency !== own)
    || (rates.air_cargo_zones.length > 0 && hasFee && fixed.currency !== own);
  const delivery = rates.ph_delivery_zones.length > 0 && (rates.ph_delivery_currency ?? "PHP") !== own;
  return [
    ...(rates.sea_cargo.some((r) => r.currency !== own) ? ["sea freight"] : []),
    ...(air ? ["air freight"] : []),
    ...(delivery ? ["Philippine delivery"] : []),
    ...(rates.packing && rates.packing.currency !== own ? ["packing"] : []),
  ];
}

export function boxCurrencyWarning(rates: Priced, company: string): string | null {
  const parts = otherCurrencyParts(rates, company);
  if (!parts.length) return null;
  // Packing alone does not stop bookings, only packing orders.
  const action = parts.length === 1 && parts[0] === "packing" ? "order packing" : "book";
  const last = parts.pop();
  const named = parts.length ? `${parts.join(", ")} and ${last}` : last;
  const verb = parts.length ? "are" : "is";
  return `Customers cannot ${action} until ${named} ${verb} priced in ${billingCurrency(company)}, your company's currency.`;
}
