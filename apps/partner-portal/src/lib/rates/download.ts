/** Hands a CSV text to the browser as a file. */
export function downloadCsv(filename: string, csv: string) {
  const url = URL.createObjectURL(new Blob([csv], { type: "text/csv;charset=utf-8" }));
  const a = Object.assign(document.createElement("a"), { href: url, download: filename });
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

/** `rate-cards-acme-cargo-2026-01-31.csv` */
export function csvFileName(kind: string, carrierName: string): string {
  const slug = carrierName.trim().toLowerCase().replace(/[^\p{L}\p{N}]+/gu, "-") || "partner";
  return `${kind}-${slug}-${new Date().toISOString().slice(0, 10)}.csv`;
}
