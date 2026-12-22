"use client";
/** Small pieces shared by the store screens. Targets are at least 44 px. */

import { type ButtonHTMLAttributes, type ReactNode } from "react";
import { useTranslations } from "next-intl";
import { cn } from "@/lib/design-system/cn";

export const FOCUS = "focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-green-signal";

export const FIELD = cn(
  "min-h-[48px] w-full min-w-0 rounded-lg border border-glass-border-bright bg-canvas-100 px-3 text-base text-white placeholder:text-white/40",
  FOCUS,
);

const TONE = {
  primary: "border-green-signal/50 bg-green-surface text-green-signal hover:shadow-glow-sm-green",
  plain: "border-glass-border-bright bg-glass-100 text-white hover:bg-glass-300",
  danger: "border-red-signal/40 bg-red-surface text-red-signal hover:bg-glass-200",
} as const;

export function Button({
  tone = "plain",
  className,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & { tone?: keyof typeof TONE }) {
  return (
    <button
      type="button"
      className={cn(
        "inline-flex min-h-[44px] items-center justify-center gap-2 rounded-lg border px-4 text-sm font-medium transition-all disabled:cursor-not-allowed disabled:opacity-40 disabled:shadow-none",
        TONE[tone],
        FOCUS,
        className,
      )}
      {...props}
    />
  );
}

export function PageTitle({ children, onRefresh }: { children: ReactNode; onRefresh?: () => void }) {
  const t = useTranslations("store.common");
  return (
    <div className="flex items-center justify-between gap-3">
      <h1 className="min-w-0 font-heading text-xl font-semibold text-white">{children}</h1>
      {onRefresh && <Button onClick={onRefresh}>{t("refresh")}</Button>}
    </div>
  );
}

export function Panel({ title, children, className }: { title?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={cn("glass-sm min-w-0 p-4", className)}>
      {title && <h2 className="mb-3 font-heading text-base font-semibold text-white">{title}</h2>}
      {children}
    </section>
  );
}

/** A tracking number or reference: always left to right, never truncated. */
export function Code({ children }: { children: ReactNode }) {
  return <bdi dir="ltr" className="break-all font-mono text-sm text-white">{children}</bdi>;
}

export function Loading() {
  const t = useTranslations("store.common");
  return <p role="status" className="py-3 text-sm text-white/60">{t("loading")}</p>;
}

export function LoadFailed({ onRetry }: { onRetry: () => void }) {
  const t = useTranslations("store.common");
  return (
    <div role="alert" className="flex flex-wrap items-center gap-3 rounded-lg border border-red-signal/30 bg-red-surface p-3 text-sm text-white/80">
      <span className="min-w-0 flex-1">{t("loadFailed")}</span>
      <Button onClick={onRetry}>{t("retry")}</Button>
    </div>
  );
}

export function Empty({ children }: { children: ReactNode }) {
  return <p className="py-3 text-sm text-white/60">{children}</p>;
}
