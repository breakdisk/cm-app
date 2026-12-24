"use client";

import { useTranslations } from "next-intl";
import { Button } from "./ui";

export function Pager({ label, page, pages, onPage }: { label: string; page: number; pages: number; onPage: (p: number) => void }) {
  const t = useTranslations("store.common");
  if (pages <= 1) return null;
  return (
    <nav aria-label={label} className="mt-3 flex items-center justify-between gap-2">
      <Button disabled={page <= 1} onClick={() => onPage(page - 1)}>{t("previous")}</Button>
      <span className="text-xs text-white/60">{t("pageOf", { page, pages })}</span>
      <Button disabled={page >= pages} onClick={() => onPage(page + 1)}>{t("next")}</Button>
    </nav>
  );
}
