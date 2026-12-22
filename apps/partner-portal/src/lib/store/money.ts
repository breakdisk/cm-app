/** Integer cents in the amount's own currency. */
export function formatMoney(cents: number, currency: string, locale: string): string {
  const amount = cents / 100;
  try {
    const format = new Intl.NumberFormat(locale, { style: "currency", currency });
    // Some currencies print without decimals; never round real cents away.
    if ((format.resolvedOptions().maximumFractionDigits ?? 2) < 2 && cents % 100 !== 0) {
      return new Intl.NumberFormat(locale, {
        style: "currency", currency, minimumFractionDigits: 2, maximumFractionDigits: 2,
      }).format(amount);
    }
    return format.format(amount);
  } catch {
    return `${amount.toFixed(2)} ${currency}`;
  }
}
