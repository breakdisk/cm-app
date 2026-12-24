"use client";
/** The hub's side of a store parcel: scan in, assign, scan out, scan back in, open cases. */
import { useEffect, useState, useSyncExternalStore } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type DirectoryEntry } from "@/lib/api/stores";
import { ScanSession } from "@/lib/stores/scans";
import { scanIntoHub } from "@/lib/stores/induct";
import type { ScanAction } from "@/lib/stores/refusals";
import { cn } from "@/lib/design-system/cn";
import { OpenCases } from "./OpenCases";
import { ScanField } from "./ScanField";
import { ScanList } from "./ScanList";
import { StorePicker } from "./StorePicker";
import { Panel } from "./ui";

const ACTIONS: ScanAction[] = ["induct", "assign", "dispatch", "return"];

// Kept outside the component so changing tabs does not lose this session's scans.
const sessions = new Map<string, ScanSession>();

function sessionFor(hubId: string): ScanSession {
  let session = sessions.get(hubId);
  if (!session) {
    session = new ScanSession(({ action, body }) => {
      if (action === "induct") return scanIntoHub({ awb: body.awb, hub_id: hubId });
      const api = createStoresApi();
      const { carrier_id, hub_id, ...scan } = body;
      if (action === "assign") return api.assignParcel({ ...scan, carrier_id: carrier_id!, hub_id: hub_id! });
      return action === "dispatch" ? api.dispatchParcel(scan) : api.returnParcel(scan);
    });
    sessions.set(hubId, session);
  }
  return session;
}

export function HubStoreParcels({ hubId, canRead }: { hubId: string; canRead: boolean }) {
  const t = useTranslations("stores");
  // Scanning in looks the shipment up, so it needs the right to read shipments.
  const actions = canRead ? ACTIONS : ACTIONS.filter((a) => a !== "induct");
  const [action, setAction] = useState<ScanAction>(actions[0]);
  const [store, setStore] = useState<DirectoryEntry>();
  const session = sessionFor(hubId);
  const entries = useSyncExternalStore(session.subscribe, session.snapshot, session.snapshot);
  const done = entries.filter((e) => e.state === "done").length;
  const [refresh, setRefresh] = useState(0);
  // Raised by a tap or a retry, which would otherwise leave focus off the field.
  const [taps, setTaps] = useState(0);
  const refocus = () => setTaps((n) => n + 1);
  // A return scan closes a case, so look again after each accepted scan.
  useEffect(() => setRefresh(done), [done]);

  function scan(awb: string) {
    if (action === "assign") {
      if (store) void session.scan("assign", { awb, carrier_id: store.carrier_id, hub_id: hubId }, store.name);
    } else {
      void session.scan(action, { awb });
    }
  }

  return (
    <div className="space-y-4">
      <Panel title={t("hubTitle")}>
        <div className="space-y-4">
          <fieldset>
            <legend className="mb-2 text-xs font-medium text-white/60">{t("scanMode")}</legend>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 xl:grid-cols-4">
              {actions.map((a) => (
                <label
                  key={a}
                  // Pointer only: arrow keys must be able to move between the choices.
                  onPointerUp={() => setTimeout(refocus)}
                  className={cn(
                    "flex min-h-[44px] cursor-pointer items-center gap-2 rounded-lg border px-3 py-2 text-sm",
                    "focus-within:ring-2 focus-within:ring-cyan-neon",
                    action === a ? "border-cyan-neon/50 bg-cyan-neon/10 text-cyan-neon" : "border-glass-border text-white/60",
                  )}
                >
                  <input type="radio" name="scan-mode" checked={action === a} onChange={() => setAction(a)} />
                  {t(`action.${a}`)}
                </label>
              ))}
            </div>
          </fieldset>
          {action === "assign" && <StorePicker label={t("storeToAssign")} status="active" value={store} onChange={setStore} />}
          <ScanField
            label={t("awb")}
            focusKey={`${store?.carrier_id}:${taps}`}
            disabled={action === "assign" && !store}
            onScan={scan}
          />
          {action === "assign" && !store && <p className="text-xs text-white/40">{t("chooseStoreFirst")}</p>}
        </div>
      </Panel>

      <Panel title={t("sessionTitle")}>
        <ScanList
          entries={entries}
          onRetry={(id) => {
            void session.retry(id);
            refocus();
          }}
        />
      </Panel>

      {canRead && <OpenCases hubId={hubId} refresh={refresh} />}
    </div>
  );
}
