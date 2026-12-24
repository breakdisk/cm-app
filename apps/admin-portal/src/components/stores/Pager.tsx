"use client";
import { useTranslations } from "next-intl";
import { btn } from "./ui";

export function Pager({ page, pages, onPage }: { page: number; pages?: number; onPage: (page: number) => void }) {
  const t = useTranslations("stores");
  if (!pages || (pages <= 1 && page === 1)) return null;
  return (
    <nav aria-label={t("pages")} className="mt-3 flex flex-wrap items-center gap-3">
      <button type="button" className={btn.secondary} disabled={page <= 1} onClick={() => onPage(page - 1)}>{t("previous")}</button>
      <span className="text-xs text-white/50">{t("pageOf", { page, pages })}</span>
      <button type="button" className={btn.secondary} disabled={page >= pages} onClick={() => onPage(page + 1)}>{t("next")}</button>
    </nav>
  );
}
