"use client";
/**
 * /rates/balikbayan — Balikbayan Box Rate Cards
 *
 * One partner's box rate card: box sizes, sea, air, PH delivery zones,
 * volumetric, add-ons, bundles, province map, and a quote simulator.
 *
 * GET /v1/carriers/:id/balikbayan-rates — 404 means nothing saved, and the
 * example prices are shown with a note. PUT sends the version that was loaded.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Link from "next/link";
import { motion } from "framer-motion";
import * as Tabs from "@radix-ui/react-tabs";
import {
  ArrowLeft, Package, Plane, MapPin, Box, Layers, Gift,
  Pencil, Save, X, RefreshCw, Download, Upload, Map, Calculator, Truck,
} from "lucide-react";
import { variants } from "@/lib/design-system/tokens";
import { GlassCard } from "@/components/ui/glass-card";
import { NeonBadge } from "@/components/ui/neon-badge";
import { carrierIdOf } from "@/lib/api/carriers";
import {
  balikbayanRatesApi,
  type BalikbayanRates,
  type BoxSize,
} from "@/lib/api/balikbayan-rates";
import { buildDefaultRates } from "@/lib/data/balikbayan-defaults";
import { exportBoxRatesCsv, parseBoxRatesCsv, tidyForSave, type BoxRates } from "@/lib/rates/box-rates-csv";
import { csvFileName, downloadCsv } from "@/lib/rates/download";
import { boxCurrencyWarning } from "@/lib/rates/box-currency";
import { useCompanyCurrency } from "@/lib/rates/currency";
import { useRatesCarrier } from "@/lib/rates/use-rates-carrier";
import { ImportRatesDialog } from "@/components/rates/ImportRatesDialog";
import { PartnerBar } from "@/components/rates/PartnerBar";
import { BoxSizesManager }      from "@/components/balikbayan/BoxSizesManager";
import { SeaCargoTab }           from "@/components/balikbayan/SeaCargoTab";
import { AirCargoTab }           from "@/components/balikbayan/AirCargoTab";
import { PhDeliveryTab }         from "@/components/balikbayan/PhDeliveryTab";
import { VolumetricTab }         from "@/components/balikbayan/VolumetricTab";
import { AddOnsTab }             from "@/components/balikbayan/AddOnsTab";
import { BundlesTab }            from "@/components/balikbayan/BundlesTab";
import { PackingTab }            from "@/components/balikbayan/PackingTab";
import { ProvinceZoneMapTab }    from "@/components/balikbayan/ProvinceZoneMapTab";
import { QuoteCalculatorTab }    from "@/components/balikbayan/QuoteCalculatorTab";

const TABS = [
  { id: "sea",          label: "Sea Cargo",        icon: Package,    editable: true  },
  { id: "air",          label: "Air Cargo",         icon: Plane,      editable: true  },
  { id: "ph",           label: "PH Delivery Zones", icon: MapPin,     editable: true  },
  { id: "volumetric",   label: "Volumetric",         icon: Box,        editable: true  },
  { id: "addons",       label: "Add-Ons",            icon: Layers,     editable: true  },
  { id: "bundles",      label: "Bundles",            icon: Gift,       editable: true  },
  { id: "packing",      label: "Packing",            icon: Truck,      editable: true  },
  { id: "province-map", label: "Province Map",       icon: Map,        editable: true  },
  { id: "quote",        label: "Quote Calculator",   icon: Calculator, editable: false },
] as const;

type TabId = typeof TABS[number]["id"];

export default function BalikbayanRatesPage() {
  const partner = useRatesCarrier();
  const { carrier } = partner;

  return (
    <motion.div
      variants={variants.staggerContainer}
      initial="hidden"
      animate="visible"
      className="flex min-w-0 flex-col gap-5 p-4 sm:p-6 [&_button]:min-h-11 [&_button]:min-w-11 [&_input]:min-h-11 [&_select]:min-h-11"
    >
      <motion.div variants={variants.fadeInUp} className="flex flex-wrap items-center gap-3">
        <Link
          href={partner.withChoice("/rates")}
          className="flex min-h-11 items-center gap-1.5 rounded-lg border border-glass-border px-3 text-xs text-white/50 hover:text-white transition-colors"
        >
          <ArrowLeft size={12} className="rtl:rotate-180" /> Rate Cards
        </Link>
        <div className="min-w-0">
          <h1 className="font-heading text-2xl font-bold text-white flex items-center gap-2">
            <Package size={20} className="shrink-0 text-cyan-neon" />
            Balikbayan Box Rates
          </h1>
          <p className="text-xs font-mono text-white/40 mt-0.5">
            {carrier ? `${carrier.name} (${carrier.code})` : "From anywhere to the Philippines"}
          </p>
        </div>
      </motion.div>

      <PartnerBar partner={partner} />

      {/* Keyed by partner: changing it drops the rates and any edit. */}
      {carrier && (
        <BoxRatesEditor key={carrierIdOf(carrier)} carrierId={carrierIdOf(carrier)} carrierName={carrier.name} />
      )}
    </motion.div>
  );
}

function BoxRatesEditor({ carrierId, carrierName }: { carrierId: string; carrierName: string }) {
  const [activeTab, setActiveTab] = useState<TabId>("sea");

  // Server-committed state; `committed` stays null when nothing is saved.
  const [committed, setCommitted] = useState<BalikbayanRates | null>(null);
  const [status, setStatus]       = useState<"loading" | "ready" | "failed">("loading");
  const [error, setError]         = useState<string | null>(null);

  // Edit-mode working copy — null = read mode
  const [editing, setEditing]     = useState<BoxRates | null>(null);
  const [saving, setSaving]       = useState(false);
  const [saved, setSaved]         = useState(false);
  const [conflict, setConflict]   = useState(false);
  const [importing, setImporting] = useState(false);
  const latest = useRef(0);
  const company = useCompanyCurrency().code;

  const load = useCallback(async () => {
    const n = ++latest.current;
    setError(null);
    setConflict(false);
    setStatus("loading");
    try {
      const data = await balikbayanRatesApi.get(carrierId);
      if (n !== latest.current) return;
      setCommitted(data);
      setStatus("ready");
    } catch (e) {
      if (n !== latest.current) return;
      setCommitted(null);
      setError((e as { message?: string }).message ?? "Failed to load rates");
      setStatus("failed");
    }
  }, [carrierId]);

  useEffect(() => { load(); }, [load]);

  const examples = useMemo(() => tidyForSave(buildDefaultRates(carrierId)), [carrierId]);
  const ready    = status === "ready";
  // Example prices only when the server says nothing is saved, never after a failure.
  const display: BoxRates | null = editing ?? (ready ? committed ?? examples : null);
  const loading  = status === "loading";
  // Not for the example prices: customers never see those.
  const priced   = editing ?? (ready ? committed : null);
  const currencyWarning = priced ? boxCurrencyWarning(priced, company) : null;

  function startEdit() {
    if (!display) return;
    setEditing(tidyForSave(display));
    setSaved(false);
    setError(null);
  }

  function cancelEdit() {
    setEditing(null);
    setError(null);
    if (conflict) load();
  }

  function exportCsv() {
    if (!display) return;
    downloadCsv(csvFileName("balikbayan-rates", carrierName), exportBoxRatesCsv(tidyForSave(display)));
  }

  function handleSizesChange(newSizes: BoxSize[], deletedIds: string[]) {
    if (!editing) return;
    const seaCargo = editing.sea_cargo.map((row) => {
      if (!deletedIds.length) return row;
      const prices = { ...row.prices };
      deletedIds.forEach((id) => delete prices[id]);
      return { ...row, prices };
    });
    const phZones = editing.ph_delivery_zones.map((zone) => {
      if (!deletedIds.length) return zone;
      const prices = { ...zone.prices };
      deletedIds.forEach((id) => delete prices[id]);
      return { ...zone, prices };
    });
    const bundles = editing.bundles.map((b) => ({ ...b, items: b.items.filter((i) => !deletedIds.includes(i.size_id)) }));
    const kept = (amounts: Record<string, number>) =>
      Object.fromEntries(Object.entries(amounts).filter(([id]) => !deletedIds.includes(id)));
    const packing = editing.packing && {
      ...editing.packing,
      box_prices: kept(editing.packing.box_prices),
      refunds: kept(editing.packing.refunds ?? {}),
    };
    setEditing({ ...editing, box_sizes: newSizes, sea_cargo: seaCargo, ph_delivery_zones: phZones, bundles, packing });
  }

  async function handleSave() {
    if (!editing) return;
    setSaving(true);
    setError(null);
    try {
      const result = await balikbayanRatesApi.save(carrierId, tidyForSave(editing), committed?.version ?? 0);
      setCommitted(result);
      setEditing(null);
      setConflict(false);
      setSaved(true);
      setTimeout(() => setSaved(false), 2500);
    } catch (e) {
      const err = e as { status?: number; message?: string };
      // The edits stay on screen whatever went wrong.
      if (err.status === 409) {
        setConflict(true);
        setError("Someone else changed these rates. Refresh and try again.");
      } else {
        setError(err.message ?? "Save failed");
      }
    } finally {
      setSaving(false);
    }
  }

  const isEditing = editing !== null;
  const button    = "flex items-center justify-center gap-1.5 rounded-lg border px-3 text-xs transition-colors disabled:opacity-40 disabled:cursor-not-allowed";
  const plain     = `${button} border-glass-border text-white/60 hover:text-white`;

  return (
    <>
      {/* ── Actions ────────────────────────────────────────────────────────── */}
      <div className="flex flex-wrap items-center gap-2">
        {saved && <span className="text-xs text-green-signal font-mono">✓ Saved</span>}

        {isEditing ? (
          <>
            <button
              onClick={handleSave}
              disabled={saving}
              className={`${button} border-green-signal/30 bg-green-surface font-medium text-green-signal hover:border-green-signal/60`}
            >
              <Save size={12} /> {saving ? "Saving…" : "Save All"}
            </button>
            <button onClick={cancelEdit} disabled={saving} className={plain}>
              <X size={12} /> Cancel
            </button>
            <button onClick={exportCsv} className={plain}>
              <Download size={12} /> Export CSV
            </button>
          </>
        ) : (
          <>
            <button
              onClick={startEdit}
              disabled={!ready}
              className={`${button} border-cyan-neon/30 bg-cyan-neon/10 font-medium text-cyan-neon hover:border-cyan-neon/60`}
            >
              <Pencil size={12} /> Edit Rates
            </button>
            <button onClick={() => setImporting(true)} disabled={!ready} className={plain}>
              <Upload size={12} /> Import CSV
            </button>
            <button onClick={exportCsv} disabled={!display} className={plain}>
              <Download size={12} /> Export CSV
            </button>
            <button onClick={load} className={plain} title="Refresh" aria-label="Refresh">
              <RefreshCw size={12} />
            </button>
          </>
        )}
      </div>

      {importing && (
        <ImportRatesDialog
          parse={(text) => parseBoxRatesCsv(text, committed ? tidyForSave(committed) : null)}
          onTemplate={exportCsv}
          onReview={(rates) => { setEditing(rates); setSaved(false); setError(null); }}
          onClose={() => setImporting(false)}
        />
      )}

      {ready && !committed && !isEditing && (
        <motion.div variants={variants.fadeInUp}>
          <GlassCard glow="amber" accent size="sm">
            <p className="text-xs font-mono text-amber-signal">
              Example prices, not saved. Import or edit to set your own.
            </p>
          </GlassCard>
        </motion.div>
      )}

      {currencyWarning && (
        <motion.div variants={variants.fadeInUp}>
          <GlassCard glow="amber" accent size="sm">
            <p role="alert" className="text-xs font-mono text-amber-signal">{currencyWarning}</p>
          </GlassCard>
        </motion.div>
      )}

      {/* ── Edit-mode banner ───────────────────────────────────────────────── */}
      {isEditing && (
        <motion.div variants={variants.fadeInUp}>
          <GlassCard glow="amber" accent size="sm">
            <p className="text-xs font-mono text-amber-signal">
              ✎ Editing mode — changes are local until you tap Save All. All tabs share one save action. A blank price means not offered.
              Box size changes cascade to Sea Cargo and PH Delivery pricing columns.
            </p>
          </GlassCard>
        </motion.div>
      )}

      {/* ── Error ─────────────────────────────────────────────────────────── */}
      {error && (
        <motion.div variants={variants.fadeInUp}>
          <GlassCard size="sm">
            <p className="text-xs font-mono text-amber-signal">{error}</p>
          </GlassCard>
        </motion.div>
      )}

      {/* ── KPI strip ─────────────────────────────────────────────────────── */}
      {display && (
        <motion.div variants={variants.fadeInUp} className="grid grid-cols-3 gap-3 sm:grid-cols-4 lg:grid-cols-7">
          {[
            { label: "Box Sizes",    value: display.box_sizes.length,                       color: "text-purple-plasma" },
            { label: "Sea Origins",  value: display.sea_cargo.length,                        color: "text-cyan-neon"    },
            { label: "Air Zones",    value: display.air_cargo_zones.length,                  color: "text-purple-plasma"},
            { label: "PH Zones",     value: display.ph_delivery_zones.length,                color: "text-green-signal" },
            { label: "Province Map", value: (display.province_zone_map ?? []).length,        color: "text-green-signal" },
            { label: "Vol. Groups",  value: display.volumetric_groups.length,                color: "text-amber-signal" },
            { label: "Bundles",      value: display.bundles.length,                          color: "text-cyan-neon"    },
          ].map((m) => (
            <GlassCard key={m.label} size="sm">
              <p className="text-2xs font-mono text-white/30 uppercase tracking-wider">{m.label}</p>
              <p className={`text-2xl font-bold font-mono mt-1 ${m.color}`}>{m.value}</p>
            </GlassCard>
          ))}
        </motion.div>
      )}

      {/* ── Loading skeleton ───────────────────────────────────────────────── */}
      {loading && (
        <motion.div variants={variants.fadeInUp}>
          <GlassCard>
            <div className="flex flex-col gap-3">
              {Array.from({ length: 5 }).map((_, i) => (
                <div key={i} className="h-8 animate-pulse rounded bg-glass-200" />
              ))}
            </div>
          </GlassCard>
        </motion.div>
      )}

      {/* ── Box sizes manager (edit mode only) ────────────────────────────── */}
      {isEditing && editing && (
        <motion.div variants={variants.fadeInUp}>
          <BoxSizesManager
            sizes={editing.box_sizes}
            onSizesChange={handleSizesChange}
          />
        </motion.div>
      )}

      {/* ── Member discounts (above the tabs, so it shows on every one) ───── */}
      {display && !loading && (
        <motion.div variants={variants.fadeInUp}>
          <GlassCard>
            <h3 className="font-heading text-sm font-semibold text-white">Member discounts</h3>
            <label className="mt-2 flex min-h-11 items-center gap-2 text-sm text-white/80">
              <input
                type="checkbox"
                aria-describedby="member-discounts-help"
                checked={!!display.member_discounts}
                disabled={!editing}
                onChange={(e) => editing && setEditing({ ...editing, member_discounts: e.target.checked })}
              />
              Accept member discounts
            </label>
            <p id="member-discounts-help" className="text-xs text-white/40">
              Silver, Gold and Platinum customers get 5, 10 or 15 % off your shipping price. You pay for this discount. Off:
              they pay your full price.
            </p>
          </GlassCard>
        </motion.div>
      )}

      {/* ── Tabs ──────────────────────────────────────────────────────────── */}
      {display && !loading && (
        <motion.div variants={variants.fadeInUp}>
          <Tabs.Root
            value={activeTab}
            onValueChange={(v) => setActiveTab(v as TabId)}
          >
            {/* Tab list */}
            <Tabs.List className="flex gap-1 overflow-x-auto border-b border-glass-border pb-0 mb-5">
              {TABS.map(({ id, label, icon: Icon, editable }) => (
                <Tabs.Trigger
                  key={id}
                  value={id}
                  onClick={(e) => e.currentTarget.scrollIntoView({ block: "nearest", inline: "center" })}
                  className={[
                    "flex shrink-0 items-center gap-1.5 px-4 py-2.5 text-xs font-medium font-mono whitespace-nowrap",
                    "border-b-2 -mb-px transition-colors outline-none",
                    activeTab === id
                      ? "border-cyan-neon text-cyan-neon"
                      : "border-transparent text-white/40 hover:text-white/70",
                  ].join(" ")}
                >
                  <Icon size={13} />
                  {label}
                  {isEditing && editable && (
                    <NeonBadge variant="amber" className="ms-1">edit</NeonBadge>
                  )}
                </Tabs.Trigger>
              ))}
            </Tabs.List>

            <Tabs.Content value="sea" className="outline-none">
              <SeaCargoTab
                rows={display.sea_cargo}
                boxSizes={display.box_sizes}
                editing={isEditing}
                onChange={(rows) => editing && setEditing({ ...editing, sea_cargo: rows })}
              />
            </Tabs.Content>

            <Tabs.Content value="air" className="outline-none">
              <AirCargoTab
                zones={display.air_cargo_zones}
                fixed={display.air_cargo_fixed}
                editing={isEditing}
                onZonesChange={(zones) => editing && setEditing({ ...editing, air_cargo_zones: zones })}
                onFixedChange={(fixed) => editing && setEditing({ ...editing, air_cargo_fixed: fixed })}
              />
            </Tabs.Content>

            <Tabs.Content value="ph" className="outline-none">
              <PhDeliveryTab
                zones={display.ph_delivery_zones}
                boxSizes={display.box_sizes}
                currency={display.ph_delivery_currency ?? "PHP"}
                onCurrencyChange={(code) => editing && setEditing({ ...editing, ph_delivery_currency: code })}
                editing={isEditing}
                onChange={(zones) => editing && setEditing({ ...editing, ph_delivery_zones: zones })}
              />
            </Tabs.Content>

            <Tabs.Content value="volumetric" className="outline-none">
              <VolumetricTab
                groups={display.volumetric_groups}
                editing={isEditing}
                onChange={(groups) => editing && setEditing({ ...editing, volumetric_groups: groups })}
              />
            </Tabs.Content>

            <Tabs.Content value="addons" className="outline-none">
              <AddOnsTab
                addons={display.addons}
                editing={isEditing}
                onChange={(addons) => editing && setEditing({ ...editing, addons })}
              />
            </Tabs.Content>

            <Tabs.Content value="bundles" className="outline-none">
              <BundlesTab
                bundles={display.bundles}
                boxSizes={display.box_sizes}
                editing={isEditing}
                onChange={(bundles) => editing && setEditing({ ...editing, bundles })}
              />
            </Tabs.Content>

            <Tabs.Content value="packing" className="outline-none">
              <PackingTab
                packing={display.packing ?? null}
                boxSizes={display.box_sizes}
                defaultCurrency={company === "AED" ? "AED" : "PHP"}
                editing={isEditing}
                onChange={(packing) => editing && setEditing({ ...editing, packing })}
              />
            </Tabs.Content>

            <Tabs.Content value="province-map" className="outline-none">
              <ProvinceZoneMapTab
                entries={display.province_zone_map ?? []}
                zones={display.ph_delivery_zones}
                editing={isEditing}
                onChange={(entries) => editing && setEditing({ ...editing, province_zone_map: entries })}
              />
            </Tabs.Content>

            <Tabs.Content value="quote" className="outline-none">
              <QuoteCalculatorTab rates={{ ...display, carrier_id: carrierId, updated_at: "" }} />
            </Tabs.Content>
          </Tabs.Root>
        </motion.div>
      )}

      {/* ── Last updated ──────────────────────────────────────────────────── */}
      {committed?.updated_at && !loading && (
        <motion.div variants={variants.fadeInUp}>
          <p className="text-2xs font-mono text-white/20 text-end">
            Last updated: {new Date(committed.updated_at).toLocaleString()}
          </p>
        </motion.div>
      )}
    </>
  );
}
