'use client';

import { useState, useEffect, useCallback, useMemo, useRef } from 'react';
import dynamic from 'next/dynamic';
import Link from 'next/link';
import { AnimatePresence, motion } from 'framer-motion';
import {
  Boxes, Truck, Weight, Package, AlertTriangle,
  Wifi, WifiOff, RefreshCw, ChevronRight, Settings2,
  Download, ArrowRight, ArrowLeft, ArrowUp, ArrowDown,
  Info, CheckCircle2, MapPin,
} from 'lucide-react';
import { toast } from 'sonner';
import { createApiClient, type ApiError } from '@/lib/api/client';
import { createConsolidationApi } from '@/lib/api/consolidation';
import type {
  TruckSpec, ConsolidationPlan, Placement, UnplacedItem,
  CreateSpecBody, UpdateSpecBody,
} from '@/lib/api/consolidation';
import { createHubsApi, hubIdOf, type Hub } from '@/lib/api/hubs';
import { useHubEvents } from '@/hooks/useHubEvents';
import { scanLine } from '@/lib/containers/scan-queue';
import { cn } from '@/lib/utils';

// R3F Canvas — SSR-disabled (WebGL needs browser).
const PackingCanvas = dynamic(() => import('./PackingCanvas'), {
  ssr: false,
  loading: () => (
    <div className="flex h-full items-center justify-center">
      <div className="h-8 w-8 animate-spin rounded-full border-2 border-cyan-500 border-t-transparent" />
    </div>
  ),
});
const TruckSpecModal = dynamic(() => import('./TruckSpecModal'), { ssr: false });

// ── Client-side collision / bounds helpers ────────────────────────────────────

function overlaps(a: Placement, b: Placement): boolean {
  return (
    a.x < b.x + b.length_cm && a.x + a.length_cm > b.x &&
    a.y < b.y + b.width_cm  && a.y + a.width_cm  > b.y &&
    a.z < b.z + b.height_cm && a.z + a.height_cm > b.z
  );
}

function canPlace(p: Placement, spec: TruckSpec, others: Placement[]): boolean {
  if (p.x + p.length_cm > spec.interior_length_cm) return false;
  if (p.y + p.width_cm  > spec.interior_width_cm)  return false;
  if (p.z + p.height_cm > spec.interior_height_cm) return false;
  if (p.x < 0 || p.y < 0 || p.z < 0)              return false;
  return !others.some(o => o.awb !== p.awb && overlaps(p, o));
}

// ── Helpers ───────────────────────────────────────────────────────────────────

function pct(used: number, total: number): number {
  if (total === 0) return 0;
  return Math.round((used / total) * 100);
}

function loadLabel(volumePct: number): { label: string; color: string } {
  if (volumePct >= 90) return { label: 'FULL',      color: '#FF3B5C' };
  if (volumePct >= 50) return { label: 'LTL',       color: '#FFAB00' };
  return                      { label: 'REMAINING', color: '#00FF88' };
}

function kgStr(grams: number): string {
  return (grams / 1000).toFixed(1);
}

// ── Built-in vehicle presets ───────────────────────────────────────────────────
// Truck specs are tenant-scoped and intentionally NOT seeded by migration
// (see hub-ops/migrations/0004_consolidation.sql — they need a real tenant_id).
// Without this fallback, a fresh tenant has zero specs, so `selectedSpec` is
// null and the 3D canvas never mounts — the operator just sees an empty
// placeholder. These presets let the 3D viewer always render an empty-truck
// layout immediately. Ids are prefixed `preset:` so we can detect them and
// persist the chosen one to the backend on first optimise (so plans can FK to
// a real spec row). Dimensions mirror TruckSpecModal's PH freight presets.
const PRESET_PREFIX = 'preset:';

const DEFAULT_SPECS: TruckSpec[] = ([
  { name: 'L300 Van',   transport_mode: 'road', size_class: 'L300',      interior_length_cm: 280,  interior_width_cm: 170, interior_height_cm: 140, max_payload_kg: 1500  },
  { name: '6-Wheeler',  transport_mode: 'road', size_class: '6Wheeler',  interior_length_cm: 520,  interior_width_cm: 220, interior_height_cm: 200, max_payload_kg: 5000  },
  { name: '10-Wheeler', transport_mode: 'road', size_class: '10Wheeler', interior_length_cm: 780,  interior_width_cm: 240, interior_height_cm: 230, max_payload_kg: 10000 },
  { name: 'FCL 20-ft',  transport_mode: 'sea',  size_class: 'FCL20',     interior_length_cm: 589,  interior_width_cm: 235, interior_height_cm: 239, max_payload_kg: 21700 },
  { name: 'FCL 40-ft',  transport_mode: 'sea',  size_class: 'FCL40',     interior_length_cm: 1203, interior_width_cm: 235, interior_height_cm: 239, max_payload_kg: 26480 },
] as const).map((p) => ({
  ...p,
  id:         `${PRESET_PREFIX}${p.size_class}`,
  tenant_id:  '',
  is_active:  true,
  created_at: new Date(0).toISOString(),
  updated_at: new Date(0).toISOString(),
}));

function isPreset(spec: TruckSpec | null): boolean {
  return !!spec && spec.id.startsWith(PRESET_PREFIX);
}

// ── Sub-components ────────────────────────────────────────────────────────────

function StatCard({
  label, value, unit, color, icon: Icon,
}: {
  label: string; value: string | number; unit?: string;
  color: string; icon: React.ElementType;
}) {
  return (
    <div className="flex flex-col gap-1 rounded-xl border border-white/10 bg-white/5 p-4 backdrop-blur-sm">
      <div className="flex items-center gap-2 text-xs text-white/50">
        <Icon size={13} />
        {label}
      </div>
      <div className="flex items-baseline gap-1">
        <span className="text-2xl font-bold font-mono" style={{ color }}>
          {value}
        </span>
        {unit && <span className="text-xs text-white/40">{unit}</span>}
      </div>
    </div>
  );
}

function ItemRow({
  awb, weightG, estimated, selected, onClick,
}: {
  awb: string; weightG: number; estimated: boolean;
  selected: boolean; onClick: () => void;
}) {
  return (
    <button
      onClick={onClick}
      className={cn(
        'flex w-full items-center justify-between rounded-lg px-3 py-2 text-left text-sm transition-all',
        selected
          ? 'bg-cyan-500/20 border border-cyan-500/40 text-cyan-300'
          : 'bg-white/5 hover:bg-white/10 text-white/70 border border-transparent',
      )}
    >
      <span className="font-mono text-xs truncate">{awb}</span>
      <div className="flex items-center gap-2 shrink-0">
        {estimated && (
          <span className="rounded-sm bg-amber-500/20 px-1 text-[10px] text-amber-400">EST</span>
        )}
        <span className="text-white/40 text-xs">{kgStr(weightG)} kg</span>
        {selected && <ChevronRight size={12} className="text-cyan-400" />}
      </div>
    </button>
  );
}

function UnplacedRow({ item }: { item: UnplacedItem }) {
  const reasonColor = {
    no_space:       '#FF3B5C',
    weight_limit:   '#FFAB00',
    zero_dimension: '#A855F7',
  }[item.reason] ?? '#FF3B5C';

  return (
    <div className="flex items-center justify-between rounded-lg bg-white/5 px-3 py-2 border border-red-500/20">
      <span className="font-mono text-xs text-white/60 truncate">{item.awb}</span>
      <span className="text-[10px] font-medium ml-2 shrink-0" style={{ color: reasonColor }}>
        {item.reason.replace(/_/g, ' ')}
      </span>
    </div>
  );
}

// ── Nudge button ──────────────────────────────────────────────────────────────

function NudgeBtn({
  icon: Icon, label, onClick, disabled,
}: { icon: React.ElementType; label: string; onClick: () => void; disabled?: boolean }) {
  return (
    <button
      onClick={onClick}
      disabled={disabled}
      title={label}
      className="flex items-center justify-center rounded-lg border border-white/10 bg-white/5 p-1.5 text-white/50 hover:bg-white/10 hover:text-white disabled:opacity-20 transition-colors"
    >
      <Icon size={12} />
    </button>
  );
}

// ── Main component ────────────────────────────────────────────────────────────

interface Props {
  hubId:       string;
  token:       string;
  /** Override root height class.
   *  - Standalone full-page route: omit (defaults to h-[calc(100vh-6rem)] md:h-[calc(100vh-7rem)]
   *    which accounts for the dashboard header + p-4/p-6 padding).
   *  - Embedded in a tabbed layout: pass "h-full" so the component fills the
   *    parent container whose height is already fixed by the tab layout. */
  heightClass?: string;
}

export default function ConsolidationPageClient({ hubId, token, heightClass }: Props) {
  // API clients
  const consolidationApi = useMemo(() => createConsolidationApi(createApiClient()), []);
  const hubsApi          = useMemo(() => createHubsApi(), []);

  // State
  const [specs,          setSpecs]          = useState<TruckSpec[]>([]);
  const [selectedSpecId, setSelectedSpecId] = useState<string>('');
  const [currentPlan,    setCurrentPlan]    = useState<ConsolidationPlan | null>(null);
  const [placements,     setPlacements]     = useState<Placement[]>([]);
  const [loading,        setLoading]        = useState(true);
  const [offline,        setOffline]        = useState(false);   // planning service unreachable
  const [usingPresets,   setUsingPresets]   = useState(false);   // showing built-in fallback specs
  const [retryKey,       setRetryKey]       = useState(0);
  const [optimizing,     setOptimizing]     = useState(false);
  const [loadingManifest, setLoadingManifest] = useState(false);
  const [manifestCount,  setManifestCount]  = useState<number | null>(null);
  const [manifestDiff,   setManifestDiff]   = useState<number>(0);
  const [selectedAwb,    setSelectedAwb]    = useState<string | null>(null);
  const [wsConnected,    setWsConnected]    = useState(false);
  const [specsModalOpen, setSpecsModalOpen] = useState(false);
  const [scanFeed,       setScanFeed]       = useState<string[]>([]);
  const [hubs,            setHubs]            = useState<Hub[]>([]);
  const [destHubId,       setDestHubId]       = useState('');
  const [showConfirmForm, setShowConfirmForm]  = useState(false);
  const [confirming,      setConfirming]       = useState(false);
  const [loadedAwbs,      setLoadedAwbs]       = useState<Set<string>>(new Set());
  const [scanInput,       setScanInput]        = useState('');
  const scanInputRef = useRef<HTMLInputElement>(null);

  // Initialise — load specs and latest plan together, then fetch the manifest
  // to (a) populate the button count, (b) auto-compute a plan when none exists,
  // and (c) detect new parcels inducted after the current draft plan was computed.
  // `retryKey` increments on manual retry to re-trigger this effect.
  useEffect(() => {
    let cancelled = false;
    async function init() {
      setLoading(true);
      setManifestDiff(0);

      // Phase 1 — specs + existing plans (settle independently so a backend
      // outage on either call still lets the 3D viewer render with presets).
      const [specsRes, plansRes] = await Promise.allSettled([
        consolidationApi.listSpecs(),
        consolidationApi.listPlans(hubId),
      ]);
      if (cancelled) return;

      const specsOk   = specsRes.status === 'fulfilled';
      const specsData = specsOk ? specsRes.value : [];
      const plans     = plansRes.status === 'fulfilled' ? plansRes.value : [];

      if (!specsOk) console.error('consolidation listSpecs error', specsRes.reason);

      // Always end up with at least one spec selected so the canvas mounts.
      // Real tenant specs win; otherwise fall back to built-in presets.
      const usingPresetsNow = specsData.length === 0;
      const activeSpecs     = usingPresetsNow ? DEFAULT_SPECS : specsData;
      const firstSpecId     = activeSpecs[0].id;
      setSpecs(activeSpecs);
      setSelectedSpecId(firstSpecId);
      setUsingPresets(usingPresetsNow);
      setOffline(!specsOk);

      const activePlan = plans[0] ?? null;
      if (activePlan) {
        setCurrentPlan(activePlan);
        setPlacements(activePlan.placements as Placement[]);
        if (activePlan.loaded_awbs.length > 0) {
          setLoadedAwbs(new Set(activePlan.loaded_awbs));
        }
      }

      // Phase 2 — manifest (non-blocking: failures here are silent and the
      // operator can always use the "Load from Manifest" button manually).
      try {
        const manifest = await hubsApi.manifest(hubId);
        if (cancelled) return;
        setManifestCount(manifest.count);

        if (!activePlan && manifest.parcels.length > 0 && !usingPresetsNow) {
          // No plan yet + real spec available → auto-compute from manifest so the
          // 3D canvas is populated immediately instead of showing an empty truck.
          const items = manifest.parcels.map(p => ({
            awb:       p.tracking_number,
            weight_g:  p.weight_g   ?? 10_000,
            length_cm: p.length_cm  ?? 0,
            width_cm:  p.width_cm   ?? 0,
            height_cm: p.height_cm  ?? 0,
          }));
          try {
            const plan = await consolidationApi.computePlan({
              hub_id:        hubId,
              truck_spec_id: firstSpecId,
              items,
            });
            if (!cancelled) {
              setCurrentPlan(plan);
              setPlacements(plan.placements as Placement[]);
            }
          } catch {
            // auto-compute failed — operator can still use "Load from Manifest"
          }
        } else if (activePlan?.status === 'draft' && manifest.parcels.length > 0) {
          // Plan exists but may be stale: count AWBs in the live manifest that
          // are not in the plan's item list so we can surface a diff badge.
          const planAwbs = new Set(
            (activePlan.items as Array<{ awb: string }>).map(i => i.awb),
          );
          const diff = manifest.parcels.filter(
            p => !planAwbs.has(p.tracking_number),
          ).length;
          if (!cancelled) setManifestDiff(diff);
        }
      } catch {
        // manifest unavailable — non-fatal, UI degrades gracefully
      }

      if (!cancelled) setLoading(false);
    }
    init();

    async function loadHubs() {
      try {
        const list = await hubsApi.list();
        setHubs(list);
      } catch {
        // non-fatal — confirm form will just show an empty dropdown
      }
    }
    loadHubs();

    return () => { cancelled = true; };
  }, [hubId, consolidationApi, retryKey]);

  // Auto-focus scan input when plan enters confirmed status.
  useEffect(() => {
    if (currentPlan?.status === 'confirmed') {
      setTimeout(() => scanInputRef.current?.focus(), 100);
    }
  }, [currentPlan?.status]);

  // WebSocket — live plan_computed and box_scanned events.
  useHubEvents({
    hubId,
    token,
    onConnect:    () => setWsConnected(true),
    onDisconnect: () => setWsConnected(false),
    onEvent: useCallback(async (event) => {
      if (event.type === 'plan_computed' && event.plan_id) {
        try {
          const plan = await consolidationApi.getPlan(event.plan_id);
          setCurrentPlan(plan);
          setPlacements(plan.placements as Placement[]);
          toast.success('Load plan updated.', { duration: 3000 });
        } catch {
          toast.error('Failed to fetch updated plan.');
        }
      }
      if (event.type === 'parcel_inducted' && event.tracking_number) {
        toast.info(`Inducted: ${event.tracking_number}${event.zone ? ` → ${event.zone}` : ''}`, { duration: 4000 });
      }
      if (event.type === 'parcel_dispatched' && event.tracking_number) {
        toast.success(`Dispatched: ${event.tracking_number}`, { duration: 4000 });
      }
      if (event.type === 'box_scanned' && event.awb) {
        setLoadedAwbs(prev => new Set([...prev, event.awb as string]));
        setScanFeed(prev => [event.awb as string, ...prev].slice(0, 20));
      }
      if (event.type === 'plan_loaded' && event.plan_id) {
        setCurrentPlan(prev => prev ? { ...prev, status: 'loaded' } : prev);
        toast.success('All parcels loaded. Close the container to send it.', { duration: 6000 });
      }
      if (event.type === 'plan_confirmed' && event.plan_id) {
        try {
          const plan = await consolidationApi.getPlan(event.plan_id);
          setCurrentPlan(plan);
          toast.success('Plan confirmed by another terminal.');
        } catch {
          toast.error('Failed to fetch confirmed plan.');
        }
      }
    }, [consolidationApi]),
  });

  // Derived values
  const selectedSpec = useMemo(
    () => specs.find(s => s.id === selectedSpecId) ?? null,
    [specs, selectedSpecId],
  );
  const unplaced: UnplacedItem[] = (currentPlan?.unplaced ?? []) as UnplacedItem[];
  const volumePct = currentPlan
    ? pct(currentPlan.volume_used_cm3, currentPlan.volume_total_cm3)
    : 0;
  const { label: loadLbl, color: loadColor } = loadLabel(volumePct);

  // Resolve the spec id to send to the optimiser. A built-in preset has no DB
  // row, so persist it on first use and swap it into the list before computing
  // (the plan's truck_spec_id FK requires a real spec). Returns null if no spec
  // is selected. Throws are handled by the caller's try/catch.
  async function resolveSpecId(): Promise<string | null> {
    const spec = specs.find(s => s.id === selectedSpecId) ?? null;
    if (!spec) return null;
    if (!isPreset(spec)) return spec.id;

    const created = await consolidationApi.createSpec({
      name:               spec.name,
      transport_mode:     spec.transport_mode,
      size_class:         spec.size_class,
      interior_length_cm: spec.interior_length_cm,
      interior_width_cm:  spec.interior_width_cm,
      interior_height_cm: spec.interior_height_cm,
      max_payload_kg:     spec.max_payload_kg,
    });
    setSpecs(prev => prev.map(s => (s.id === spec.id ? created : s)));
    setSelectedSpecId(created.id);
    setUsingPresets(false);
    return created.id;
  }

  // ── Load from Hub Manifest ──────────────────────────────────────────────────
  async function handleLoadManifest() {
    setLoadingManifest(true);
    try {
      const manifest = await hubsApi.manifest(hubId);
      setManifestCount(manifest.count);
      // Build BoxItem list from inductions.
      // Real weight + dims are now enriched from order-intake by the hub-ops
      // manifest endpoint. When a parcel has actual declared dimensions those
      // are passed through directly. When they are null (order-intake
      // unreachable, or merchant didn't declare dims) we pass 0 so the server
      // estimates via DIM factor — those boxes get the "EST" badge in the viewer.
      const items = manifest.parcels.map(p => ({
        awb:       p.tracking_number,
        weight_g:  p.weight_g   ?? 10_000,  // fall back to 10 kg if unavailable
        length_cm: p.length_cm  ?? 0,
        width_cm:  p.width_cm   ?? 0,
        height_cm: p.height_cm  ?? 0,
      }));

      if (items.length === 0) return;

      // Immediately run the optimiser with the manifest items.
      const specId = await resolveSpecId();
      if (!specId) return;
      setOptimizing(true);
      try {
        const plan = await consolidationApi.computePlan({
          hub_id:        hubId,
          truck_spec_id: specId,
          items,
        });
        setCurrentPlan(plan);
        setPlacements(plan.placements as Placement[]);
        setManifestDiff(0);
      } finally {
        setOptimizing(false);
      }
    } catch (e) {
      const msg = (e as { message?: string })?.message ?? 'Failed to load manifest.';
      toast.error(msg);
    } finally {
      setLoadingManifest(false);
    }
  }

  // ── Re-optimise ─────────────────────────────────────────────────────────────
  async function handleOptimize() {
    if (!selectedSpecId) return;
    setOptimizing(true);
    try {
      // Use items from the current plan if one exists, otherwise the manifest fallback.
      const items = currentPlan
        ? (currentPlan.items as Array<{ awb: string; weight_g: number; length_cm: number; width_cm: number; height_cm: number }>)
        : [];

      if (items.length === 0) {
        // Auto-load manifest if no items available yet.
        await handleLoadManifest();
        return;
      }

      const specId = await resolveSpecId();
      if (!specId) return;
      const plan = await consolidationApi.computePlan({
        hub_id:        hubId,
        truck_spec_id: specId,
        items,
      });
      setCurrentPlan(plan);
      setPlacements(plan.placements as Placement[]);
    } catch (e) {
      const msg = (e as { message?: string })?.message ?? 'Optimisation failed.';
      toast.error(msg);
    } finally {
      setOptimizing(false);
    }
  }

  async function handleConfirm() {
    if (!currentPlan || !selectedSpec || !destHubId) return;
    setConfirming(true);
    try {
      const planSpec = specs.find(s => s.id === currentPlan.truck_spec_id) ?? selectedSpec;
      const confirmed = await consolidationApi.confirmPlan(currentPlan.id, {
        destination_hub_id: destHubId,
        transport_mode: planSpec.transport_mode as 'road' | 'sea' | 'air',
      });
      setCurrentPlan(confirmed);
      setShowConfirmForm(false);
      toast.success('Plan confirmed — container created. Ready for scanning.');
    } catch (e) {
      toast.error((e as { message?: string })?.message ?? 'Failed to confirm plan.');
    } finally {
      setConfirming(false);
    }
  }

  async function handleScan(awb: string) {
    if (!currentPlan) return;
    try {
      const result = await consolidationApi.scanPiece(currentPlan.id, awb);
      if (result.awb_complete) setLoadedAwbs(prev => new Set([...prev, result.awb]));
      if (result.plan_status === 'loaded') {
        setCurrentPlan(prev => prev ? { ...prev, status: 'loaded' } : prev);
        toast.success('All parcels loaded. Close the container to send it.');
      } else if (!result.awb_complete) {
        toast.success(`Box ${result.loaded_pieces} of ${result.expected_pieces} loaded`);
      } else {
        toast.success(`Loaded ${result.loaded_count} / ${result.total_count}`);
      }
    } catch (e: unknown) {
      const { code, message, status } = e as Partial<ApiError>;
      if (code === 'already_loaded') {
        toast(message);
      } else {
        toast.error(status === undefined ? `${awb}: not saved. Scan it again.` : (message ?? 'Scan failed.'));
      }
    }
  }
  const handleScanRef = useRef(handleScan);
  handleScanRef.current = handleScan;
  // A hand scanner is faster than the server: later scans wait their turn.
  const scan = useMemo(() => scanLine({ send: awb => handleScanRef.current(awb) }), []);

  // ── Nudge (keyboard + buttons) ───────────────────────────────────────────────
  const handleNudge = useCallback(async (awb: string, axis: 'x' | 'y' | 'z', delta: number) => {
    if (!currentPlan || !selectedSpec) return;
    const idx = placements.findIndex(p => p.awb === awb);
    if (idx < 0) return;

    const old = placements[idx];
    const updated: Placement = {
      ...old,
      x: axis === 'x' ? old.x + delta : old.x,
      y: axis === 'y' ? old.y + delta : old.y,
      z: axis === 'z' ? old.z + delta : old.z,
    };

    const others = placements.filter((_, i) => i !== idx);
    if (!canPlace(updated, selectedSpec, others)) return;  // collision — ignore

    const newPlacements = [...placements];
    newPlacements[idx] = updated;
    setPlacements(newPlacements);

    try {
      await consolidationApi.updatePlacements(currentPlan.id, newPlacements);
    } catch (e) {
      // Revert on server error
      setPlacements(placements);
    }
  }, [placements, currentPlan, selectedSpec, consolidationApi]);

  // ── Spec management ──────────────────────────────────────────────────────────
  async function handleCreateSpec(body: CreateSpecBody) {
    const spec = await consolidationApi.createSpec(body);
    if (usingPresets) {
      // First real spec ever — drop the built-in presets, select it, and
      // dismiss the modal so the canvas reflects the saved vehicle.
      setSpecs([spec]);
      setSelectedSpecId(spec.id);
      setUsingPresets(false);
      setSpecsModalOpen(false);
    } else {
      setSpecs(prev => [...prev, spec]);
      if (!selectedSpecId) {
        setSelectedSpecId(spec.id);
        setSpecsModalOpen(false);
      }
    }
  }

  async function handleUpdateSpec(id: string, body: UpdateSpecBody) {
    try {
      const updated = await consolidationApi.updateSpec(id, body);
      setSpecs(prev => prev.map(s => s.id === id ? updated : s));
      toast.success('Vehicle spec updated.');
    } catch (e) {
      toast.error((e as { message?: string })?.message ?? 'Failed to update spec.');
      throw e;
    }
  }

  // ── Selected box info ────────────────────────────────────────────────────────
  const selectedPlacement = placements.find(p => p.awb === selectedAwb) ?? null;

  // Height sentinel used by loading / error states — identical logic to the
  // main content wrapper so the full viewport area is always claimed.
  const rootH = heightClass ?? 'h-[calc(100vh-6rem)] md:h-[calc(100vh-7rem)]';

  if (loading) {
    return (
      <div className={cn('flex items-center justify-center', rootH)}>
        <div className="flex flex-col items-center gap-3">
          <div className="h-8 w-8 animate-spin rounded-full border-2 border-cyan-500 border-t-transparent" />
          <span className="text-sm text-white/40">Loading consolidation plan…</span>
        </div>
      </div>
    );
  }

  return (
    <>
      <div className={cn('flex gap-4 p-4 overflow-hidden', rootH)}>

        {/* ── Left panel ─────────────────────────────────────────────── */}
        <div className="flex w-64 shrink-0 flex-col gap-3 overflow-y-auto">

          {/* WS status */}
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-xs">
              {wsConnected
                ? <><Wifi size={12} className="text-green-400" /><span className="text-green-400">Live</span></>
                : <><WifiOff size={12} className="text-white/30" /><span className="text-white/30">Offline</span></>}
            </div>
            <button
              onClick={() => setSpecsModalOpen(true)}
              className="flex items-center gap-1 text-xs text-white/40 hover:text-white/70 transition-colors"
            >
              <Settings2 size={12} />
              Manage Specs
            </button>
          </div>

          {/* Planning-service offline — non-blocking; presets keep the viewer alive */}
          {offline && (
            <div className="flex items-center justify-between gap-2 rounded-xl border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-300">
              <span className="flex items-center gap-1.5">
                <AlertTriangle size={12} /> Planning service offline — showing presets
              </span>
              <button
                onClick={() => setRetryKey(k => k + 1)}
                title="Retry"
                className="text-amber-200 hover:text-white transition-colors"
              >
                <RefreshCw size={12} />
              </button>
            </div>
          )}

          {/* Fresh tenant with no saved specs yet — guide ops to persist one */}
          {!offline && usingPresets && (
            <div className="rounded-xl border border-cyan-500/20 bg-cyan-500/5 px-3 py-2 text-[11px] leading-relaxed text-cyan-300/80">
              <span className="flex items-center gap-1.5 font-semibold text-cyan-300">
                <Info size={11} /> Default vehicle presets
              </span>
              <span className="mt-0.5 block text-cyan-300/60">
                Pick a vehicle to preview the 3D layout. Save your own dimensions via{' '}
                <span className="font-semibold text-cyan-300">Manage Specs</span>.
              </span>
            </div>
          )}

          {/* Load status badge */}
          {currentPlan && (
            <div
              className="flex items-center justify-between rounded-xl border px-4 py-3"
              style={{ borderColor: loadColor + '40', background: loadColor + '10' }}
            >
              <span className="text-sm font-bold tracking-widest" style={{ color: loadColor }}>
                {loadLbl}
              </span>
              <span className="text-2xl font-mono font-black" style={{ color: loadColor }}>
                {volumePct}%
              </span>
            </div>
          )}

          {/* KPI cards */}
          {currentPlan && <>
            <StatCard label="Volume used"    value={volumePct}                                 unit="%" color="#00E5FF" icon={Boxes}   />
            <StatCard label="Total weight"   value={currentPlan.total_weight_kg.toFixed(1)}    unit="kg" color="#A855F7" icon={Weight}  />
            <StatCard label="Pieces placed"  value={currentPlan.piece_count}                              color="#00FF88" icon={Package} />
            {unplaced.length > 0 && (
              <StatCard label="Unplaced" value={unplaced.length} color="#FF3B5C" icon={AlertTriangle} />
            )}
          </>}

          {/* Vehicle selector */}
          <div className="flex flex-col gap-1">
            <label className="text-[11px] text-white/40 uppercase tracking-wider">Vehicle</label>
            <select
              value={selectedSpecId}
              onChange={e => setSelectedSpecId(e.target.value)}
              className="rounded-lg border border-white/10 bg-white/5 px-3 py-2 text-sm text-white backdrop-blur-sm focus:border-cyan-500 focus:outline-none"
            >
              {specs.map(s => (
                <option key={s.id} value={s.id} className="bg-gray-900">{s.name}</option>
              ))}
              {specs.length === 0 && <option disabled>No specs — click Manage Specs</option>}
            </select>
          </div>

          {/* Actions */}
          <div className="flex flex-col gap-2">
            <button
              onClick={handleOptimize}
              disabled={optimizing || !selectedSpecId}
              className={cn(
                'flex items-center justify-center gap-2 rounded-xl py-3 text-sm font-semibold transition-all',
                'border border-cyan-500/50 bg-cyan-500/10 text-cyan-300',
                'hover:bg-cyan-500/20 hover:border-cyan-400 disabled:opacity-40 disabled:cursor-not-allowed',
              )}
            >
              <RefreshCw size={14} className={optimizing ? 'animate-spin' : ''} />
              {optimizing ? 'Optimising…' : 'Re-optimise Load'}
            </button>

            <button
              onClick={handleLoadManifest}
              disabled={loadingManifest || optimizing || !selectedSpecId}
              className={cn(
                'flex items-center justify-center gap-2 rounded-xl py-2.5 text-sm font-semibold transition-all',
                manifestDiff > 0
                  ? 'border border-amber-500/50 bg-amber-500/10 text-amber-300 hover:bg-amber-500/20'
                  : 'border border-purple-500/40 bg-purple-500/10 text-purple-300 hover:bg-purple-500/20',
                'disabled:opacity-40 disabled:cursor-not-allowed',
              )}
            >
              <Download size={14} className={loadingManifest ? 'animate-bounce' : ''} />
              {loadingManifest ? 'Loading…' : manifestCount !== null
                ? `Reload Manifest (${manifestCount})`
                : 'Load from Manifest'}
            </button>

            {manifestDiff > 0 && currentPlan?.status === 'draft' && (
              <div className="flex items-center gap-2 rounded-xl border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-300">
                <AlertTriangle size={11} className="shrink-0" />
                <span>
                  {manifestDiff} new item{manifestDiff !== 1 ? 's' : ''} inducted since last plan
                </span>
              </div>
            )}

          {currentPlan?.status === 'draft' && placements.length > 0 && (
            <div className="flex flex-col gap-2">
              {!showConfirmForm ? (
                <button
                  onClick={() => setShowConfirmForm(true)}
                  className={cn(
                    'flex items-center justify-center gap-2 rounded-xl py-3 text-sm font-semibold transition-all',
                    'border border-green-500/50 bg-green-500/10 text-green-300',
                    'hover:bg-green-500/20 hover:border-green-400',
                  )}
                >
                  <CheckCircle2 size={14} />
                  Confirm &amp; Create Container
                </button>
              ) : (
                <div className="flex flex-col gap-2 rounded-xl border border-green-500/20 bg-green-500/5 p-3">
                  <p className="text-[11px] text-green-300/70 uppercase tracking-wider">Destination Hub</p>
                  <select
                    value={destHubId}
                    onChange={e => setDestHubId(e.target.value)}
                    className="rounded-lg border border-white/10 bg-white/5 px-3 py-2 text-sm text-white focus:border-green-400 focus:outline-none"
                  >
                    <option value="">Select destination…</option>
                    {hubs.map(h => {
                      const hid = hubIdOf(h);
                      return hid !== hubId ? (
                        <option key={hid} value={hid} className="bg-gray-900">{h.name}</option>
                      ) : null;
                    })}
                  </select>
                  <div className="flex gap-2">
                    <button
                      onClick={handleConfirm}
                      disabled={!destHubId || confirming}
                      className="flex-1 rounded-lg bg-green-500/20 py-2 text-sm font-semibold text-green-300 hover:bg-green-500/30 disabled:opacity-40 transition-colors"
                    >
                      {confirming ? 'Confirming…' : 'Confirm'}
                    </button>
                    <button
                      onClick={() => setShowConfirmForm(false)}
                      className="rounded-lg bg-white/5 px-3 py-2 text-sm text-white/50 hover:bg-white/10 transition-colors"
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              )}
            </div>
          )}
          </div>

          {/* ── Confirmed mode: scan input ────────────────────────── */}
          {currentPlan?.status === 'confirmed' && (
            <div className="flex flex-col gap-3">
              {/* Progress bar */}
              <div>
                <div className="mb-1 flex justify-between text-[11px] text-white/40">
                  <span className="uppercase tracking-wider">Loading progress</span>
                  <span className="font-mono text-green-400">
                    {loadedAwbs.size} / {currentPlan.piece_count}
                  </span>
                </div>
                <div className="h-2 w-full overflow-hidden rounded-full bg-white/10">
                  <div
                    className="h-full rounded-full transition-all duration-300"
                    style={{
                      width:      `${currentPlan.piece_count > 0 ? (loadedAwbs.size / currentPlan.piece_count) * 100 : 0}%`,
                      background: '#00FF88',
                      boxShadow:  '0 0 8px #00FF8880',
                    }}
                  />
                </div>
              </div>

              {/* AWB scan input */}
              <div className="flex flex-col gap-1">
                <label className="text-[11px] text-white/40 uppercase tracking-wider">Scan AWB</label>
                <input
                  ref={scanInputRef}
                  type="text"
                  value={scanInput}
                  onChange={e => setScanInput(e.target.value)}
                  onKeyDown={e => { if (e.key === 'Enter') { scan(scanInput); setScanInput(''); } }}
                  placeholder="Scan or type AWB…"
                  autoFocus
                  className="rounded-lg border border-white/10 bg-white/5 px-3 py-2 text-sm font-mono text-white placeholder-white/20 focus:border-green-400 focus:outline-none"
                />
              </div>

              {/* Piece checklist */}
              <div>
                <div className="mb-1 text-[11px] uppercase tracking-wider text-white/40">
                  Pieces ({placements.length})
                </div>
                <div className="flex max-h-48 flex-col gap-0.5 overflow-y-auto">
                  {placements.map(p => (
                    <div
                      key={p.awb}
                      className={cn(
                        'flex items-center gap-2 rounded-lg px-2 py-1 text-xs transition-colors',
                        loadedAwbs.has(p.awb)
                          ? 'bg-green-500/10 text-green-400'
                          : 'bg-white/5 text-white/40',
                      )}
                    >
                      <CheckCircle2
                        size={11}
                        className={loadedAwbs.has(p.awb) ? 'text-green-400' : 'text-white/20'}
                      />
                      <span className="truncate font-mono">{p.awb}</span>
                    </div>
                  ))}
                </div>
              </div>
            </div>
          )}

          {/* ── Loaded mode: success banner ───────────────────────── */}
          {currentPlan?.status === 'loaded' && (
            <div className="flex flex-col gap-3 rounded-xl border border-green-500/30 bg-green-500/10 p-4">
              <div className="flex items-center gap-2 text-green-400">
                <CheckCircle2 size={16} />
                <span className="text-sm font-semibold">All parcels loaded. Close the container to send it.</span>
              </div>
              {currentPlan.container_id && (
                <>
                  <div className="flex flex-col gap-1">
                    <span className="text-[10px] text-white/40 uppercase tracking-wider">Container ID</span>
                    <div className="flex items-center gap-2">
                      <span className="flex-1 truncate rounded bg-white/5 px-2 py-1 font-mono text-[11px] text-green-300">
                        {currentPlan.container_id}
                      </span>
                      <button
                        onClick={() => {
                          navigator.clipboard.writeText(currentPlan.container_id!);
                          toast.success('Copied');
                        }}
                        className="shrink-0 text-[10px] text-white/40 hover:text-white transition-colors"
                      >
                        Copy
                      </button>
                    </div>
                  </div>
                  <Link
                    href={`/hub-transfer/${currentPlan.container_id}`}
                    className="flex items-center justify-center gap-1.5 rounded-lg bg-white/5 py-2 text-xs text-cyan-400 hover:bg-white/10 transition-colors"
                  >
                    <MapPin size={11} />
                    Open the container
                  </Link>
                </>
              )}
            </div>
          )}

          {/* Selected box info + nudge controls */}
          <AnimatePresence>
            {selectedPlacement && (
              <motion.div
                key="box-detail"
                initial={{ opacity: 0, y: 8 }}
                animate={{ opacity: 1, y: 0 }}
                exit={{ opacity: 0, y: 8 }}
                className="rounded-xl border border-purple-500/30 bg-purple-500/10 p-3 text-xs space-y-3"
              >
                <div className="font-mono font-semibold text-purple-300 truncate">
                  {selectedPlacement.awb}
                </div>

                {/* Dimensions & weight */}
                <div className="grid grid-cols-2 gap-x-3 gap-y-1 text-white/60">
                  <span>L×W×H</span>
                  <span className="font-mono text-white/80 text-right">
                    {selectedPlacement.length_cm}×{selectedPlacement.width_cm}×{selectedPlacement.height_cm} cm
                  </span>
                  <span>Weight</span>
                  <span className="font-mono text-white/80 text-right">{kgStr(selectedPlacement.weight_g)} kg</span>
                  <span>Position</span>
                  <span className="font-mono text-white/80 text-right">
                    ({selectedPlacement.x}, {selectedPlacement.y}, {selectedPlacement.z})
                  </span>
                  {selectedPlacement.estimated && (
                    <span className="col-span-2 text-amber-400 flex items-center gap-1">
                      <Info size={10} /> Dims estimated from weight
                    </span>
                  )}
                </div>

                {/* Nudge controls */}
                <div className="space-y-1.5">
                  <p className="text-[10px] uppercase tracking-wider text-white/30">Nudge (10 cm)</p>

                  {/* X axis — length (forward/back) */}
                  <div className="flex items-center gap-1.5">
                    <span className="w-4 text-[10px] font-mono text-white/30">X</span>
                    <NudgeBtn icon={ArrowLeft}  label="X −10 cm" onClick={() => handleNudge(selectedPlacement.awb, 'x', -10)} />
                    <NudgeBtn icon={ArrowRight} label="X +10 cm" onClick={() => handleNudge(selectedPlacement.awb, 'x',  10)} />
                    <span className="ml-auto font-mono text-[10px] text-white/40">{selectedPlacement.x} cm</span>
                  </div>

                  {/* Y axis — width (left/right) */}
                  <div className="flex items-center gap-1.5">
                    <span className="w-4 text-[10px] font-mono text-white/30">Y</span>
                    <NudgeBtn icon={ArrowLeft}  label="Y −10 cm" onClick={() => handleNudge(selectedPlacement.awb, 'y', -10)} />
                    <NudgeBtn icon={ArrowRight} label="Y +10 cm" onClick={() => handleNudge(selectedPlacement.awb, 'y',  10)} />
                    <span className="ml-auto font-mono text-[10px] text-white/40">{selectedPlacement.y} cm</span>
                  </div>

                  {/* Z axis — height (up/down) */}
                  <div className="flex items-center gap-1.5">
                    <span className="w-4 text-[10px] font-mono text-white/30">Z</span>
                    <NudgeBtn icon={ArrowDown} label="Z −10 cm" onClick={() => handleNudge(selectedPlacement.awb, 'z', -10)} />
                    <NudgeBtn icon={ArrowUp}   label="Z +10 cm" onClick={() => handleNudge(selectedPlacement.awb, 'z',  10)} />
                    <span className="ml-auto font-mono text-[10px] text-white/40">{selectedPlacement.z} cm</span>
                  </div>

                  {/* Keyboard hint */}
                  <p className="text-[10px] text-white/20 pt-1">
                    ← → ↑ ↓ move X/Y · Shift+↑↓ move Z
                  </p>
                </div>
              </motion.div>
            )}
          </AnimatePresence>
        </div>

        {/* ── Centre — 3D viewer ────────────────────────────────────── */}
        <div className="flex-1 overflow-hidden rounded-2xl border border-white/10">
          {selectedSpec ? (
            <PackingCanvas
              spec={selectedSpec}
              placements={placements}
              selectedAwb={selectedAwb}
              onSelect={setSelectedAwb}
              onNudge={handleNudge}
              loadedAwbs={loadedAwbs}
            />
          ) : (
            <div className="flex h-full items-center justify-center">
              <div className="text-center text-white/30">
                <Truck size={48} className="mx-auto mb-3 opacity-30" />
                <p className="text-sm">Select a vehicle spec to view the 3D layout</p>
                <button
                  onClick={() => setSpecsModalOpen(true)}
                  className="mt-3 text-xs text-cyan-400 hover:underline"
                >
                  Add vehicle specs →
                </button>
              </div>
            </div>
          )}
        </div>

        {/* ── Right panel — items + unplaced + scan feed ────────────── */}
        <div className="flex w-64 shrink-0 flex-col gap-3 overflow-y-auto">

          {/* Placed items */}
          <div>
            <div className="mb-2 text-[11px] uppercase tracking-wider text-white/40">
              Placed ({placements.length})
            </div>
            <div className="flex flex-col gap-1">
              {placements.map(p => (
                <ItemRow
                  key={p.awb}
                  awb={p.awb}
                  weightG={p.weight_g}
                  estimated={p.estimated}
                  selected={selectedAwb === p.awb}
                  onClick={() => setSelectedAwb(prev => prev === p.awb ? null : p.awb)}
                />
              ))}
              {placements.length === 0 && (
                <p className="text-xs text-white/30 px-2">
                  No items — click <span className="text-purple-400">Load from Manifest</span> to begin
                </p>
              )}
            </div>
          </div>

          {/* Unplaced */}
          {unplaced.length > 0 && (
            <div>
              <div className="mb-2 text-[11px] uppercase tracking-wider text-red-400/70">
                Unplaced ({unplaced.length})
              </div>
              <div className="flex flex-col gap-1">
                {unplaced.map(u => <UnplacedRow key={u.awb} item={u} />)}
              </div>
            </div>
          )}

          {/* Scan feed */}
          {scanFeed.length > 0 && (
            <div>
              <div className="mb-2 text-[11px] uppercase tracking-wider text-white/40">
                Scan feed
              </div>
              <div className="flex flex-col gap-1">
                {scanFeed.map((id, i) => (
                  <div key={i} className="rounded-lg bg-white/5 px-3 py-1.5 text-xs font-mono text-green-400">
                    {id}
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Truck spec modal */}
      <AnimatePresence>
        {specsModalOpen && (
          <TruckSpecModal
            specs={specs}
            onClose={() => setSpecsModalOpen(false)}
            onCreate={handleCreateSpec}
            onUpdate={handleUpdateSpec}
            initiallyAdding={specs.length === 0}
          />
        )}
      </AnimatePresence>
    </>
  );
}
