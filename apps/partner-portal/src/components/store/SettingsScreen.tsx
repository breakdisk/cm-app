"use client";
/** The store's profile, rate and status, as the company's administrator set them. */

import { type ReactNode } from "react";
import { useLocale, useTranslations } from "next-intl";
import { useStore } from "@/contexts/store-context";
import { formatMoney } from "@/lib/store/money";
import { storeCan } from "@/lib/store/permissions";
import { useDate } from "./EntryList";
import { Code, Empty, LoadFailed, Loading, PageTitle, Panel } from "./ui";

const STATUSES = ["applied", "active", "paused", "suspended", "offboarded"];

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1 py-2 sm:flex-row sm:justify-between sm:gap-4">
      <dt className="text-sm text-white/60">{label}</dt>
      <dd className="min-w-0 break-words text-sm text-white sm:text-end">{children}</dd>
    </div>
  );
}

export function SettingsScreen() {
  const t = useTranslations("store.settings");
  const ts = useTranslations("store.status");
  const locale = useLocale();
  const date = useDate();
  const { store, loading, failed, reload, permissions } = useStore();

  return (
    <div className="mx-auto max-w-2xl space-y-4">
      <PageTitle onRefresh={reload}>{t("title")}</PageTitle>
      <p className="text-sm text-white/60">{t("readOnly")}</p>
      {failed && <LoadFailed onRetry={reload} />}
      {!store && loading && <Loading />}

      {store && (
        <>
          <Panel title={t("status")}>
            <dl className="divide-y divide-glass-border">
              <Row label={t("status")}>{STATUSES.includes(store.status) ? ts(store.status) : store.status}</Row>
              {store.status_reason && <Row label={t("reason")}><bdi>{store.status_reason}</bdi></Row>}
            </dl>
          </Panel>

          <Panel title={t("profile")}>
            <dl className="divide-y divide-glass-border">
              <Row label={t("name")}><bdi>{store.name}</bdi></Row>
              <Row label={t("email")}><bdi dir="ltr">{store.contact_email}</bdi></Row>
              {store.contact_phone && <Row label={t("phone")}><bdi dir="ltr">{store.contact_phone}</bdi></Row>}
              {store.lat !== undefined && store.lng !== undefined && (
                <Row label={t("location")}><Code>{`${store.lat}, ${store.lng}`}</Code></Row>
              )}
              {store.daily_capacity !== undefined && <Row label={t("capacity")}>{store.daily_capacity}</Row>}
              {store.max_weight_g !== undefined && (
                <Row label={t("maxWeight")}>{t("kilograms", { value: store.max_weight_g / 1000 })}</Row>
              )}
            </dl>
          </Panel>

          {storeCan(permissions).money && (
            <Panel title={t("rate")}>
              {store.rate ? (
                <dl className="divide-y divide-glass-border">
                  <Row label={t("deliveryFee")}>
                    <bdi>{formatMoney(store.rate.delivery_fee_cents, store.rate.currency, locale)}</bdi>
                  </Row>
                  <Row label={t("failedFee")}>
                    <bdi>{formatMoney(store.rate.failed_attempt_fee_cents, store.rate.currency, locale)}</bdi>
                  </Row>
                  <Row label={t("since")}>{date(store.rate.effective_from)}</Row>
                </dl>
              ) : (
                <Empty>{t("noRate")}</Empty>
              )}
            </Panel>
          )}
        </>
      )}
    </div>
  );
}
