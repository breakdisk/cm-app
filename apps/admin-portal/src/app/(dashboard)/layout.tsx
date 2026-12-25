"use client";

import { useState, useEffect, useCallback, type ReactNode } from "react";
import { usePathname } from "next/navigation";
import { CASH_PATH, useCashNavLabel } from "@/components/finance/cash-nav-label";
import Link from "next/link";
import { motion, AnimatePresence } from "framer-motion";
import {
  Map,
  Users,
  Truck,
  Building2,
  Boxes,
  BarChart3,
  Bot,
  Bell,
  MapPin,
  Package,
  Settings,
  ShieldCheck,
  Store,
  Receipt,
  Banknote,
  Workflow,
  ChevronLeft,
  ChevronRight,
  LogOut,
  Zap,
  Menu,
  X,
  Container, Bike, QrCode, BadgePercent, PackageOpen } from "lucide-react";
import { cn } from "@/lib/design-system/cn";
import { DriverRosterProvider } from "@/context/driver-roster-context";
import { usePermissions } from "@/hooks/usePermissions";
import { signOut } from "@/lib/auth/sign-out";
import { authFetch } from "@/lib/auth/auth-fetch";
import { useTranslations } from "next-intl";
import { STORES_PERMISSION, filterNav } from "@/lib/stores/access";

const API_BASE = process.env.NEXT_PUBLIC_API_URL ?? "http://localhost:8000";

// ─── Types ────────────────────────────────────────────────────────────────────

interface NavItem {
  label: string;
  href: string;
  icon: React.ElementType;
  badge?: string | number;
  /** Permission required to see this nav item. Undefined = visible to all authenticated users. */
  requiredPermission?: string;
}

interface DashboardLayoutProps {
  children: ReactNode;
}

// ─── Nav config ───────────────────────────────────────────────────────────────

const NAV_ITEMS: NavItem[] = [
  { label: "Dispatch Console", href: "/dispatch",    icon: Map,        requiredPermission: "dispatch:view"      },
  { label: "Shipments",        href: "/shipments",   icon: Package,    requiredPermission: "shipments:read"     },
  { label: "Box Orders",       href: "/box-orders",  icon: PackageOpen, requiredPermission: "shipments:update" },
  { label: "Drivers",          href: "/drivers",     icon: Users,      requiredPermission: "drivers:read"       },
  // Separate from Drivers on purpose: those are driver-ops employees on
  // routes; these are field-ops gig couriers (ADR-0015). Two services, two
  // identity rows, no link between them even for the same human.
  { label: "OmniDeliv Couriers", href: "/couriers", icon: Bike,      requiredPermission: "drivers:read"       },
  { label: "Compliance",       href: "/compliance",  icon: ShieldCheck,requiredPermission: "compliance:review"  },
  { label: "Fleet",            href: "/fleet",       icon: Truck,      requiredPermission: "fleet:read"         },
  { label: "Hubs",             href: "/hubs",        icon: Building2,  requiredPermission: "dispatch:view"      },
  { label: "Hub Transfer",     href: "/hub-transfer",icon: Container,  requiredPermission: "dispatch:view"      },
  { label: "Carriers",         href: "/carriers",    icon: Boxes,      requiredPermission: "carriers:read"      },
  { label: "Marketplace",      href: "/marketplace", icon: Store                                                },
  // Neighborhood MicroHubs; the label is translated in the layout.
  { label: "MicroHubs",        href: "/stores",     icon: Store,      requiredPermission: STORES_PERMISSION },
  { label: "OmniDeliv Vendors",href: "/vendors",     icon: Store,      requiredPermission: "vendors:manage"     },
  { label: "Delivery orders",  href: "/omnideliv-orders", icon: Store, requiredPermission: "vendors:manage" },
  // Table QR ordering. Operator-owned on purpose: a foodcourt venue spans
  // many vendors, each a separate merchant account this same permission
  // approved, so no single merchant can own the link between them.
  { label: "Venues & Tables", href: "/venues",     icon: QrCode,     requiredPermission: "vendors:manage"     },
  // Move app promotions: codes, the loyalty ladder, company rates, credit.
  { label: "Promotions",       href: "/promotions",  icon: BadgePercent, requiredPermission: "campaigns:create" },
  { label: "Finance",          href: "/finance",     icon: Receipt,    requiredPermission: "payments:read"      },
  { label: "Driver cash",      href: CASH_PATH,    icon: Banknote,   requiredPermission: "payments:reconcile" },
  { label: "Analytics",        href: "/analytics",   icon: BarChart3,  requiredPermission: "analytics:view"     },
  { label: "AI Agents",        href: "/ai-agents",   icon: Bot,        requiredPermission: "users:manage"       },
  { label: "Automation",       href: "/automation",  icon: Workflow,   requiredPermission: "users:manage"       },
  // Badge count will be wired once we have a lightweight `/alerts/count`
  // endpoint; polling the full aggregator from the sidebar on every page
  // is wasteful. Showing a static number was misleading.
  { label: "Alerts",           href: "/alerts",      icon: Bell,       requiredPermission: "shipments:read"     },
  { label: "Map View",         href: "/map",         icon: MapPin,     requiredPermission: "dispatch:view"      },
  { label: "Settings",         href: "/settings",    icon: Settings,   requiredPermission: "api_keys:manage"    },
];

// ─── Page title map ───────────────────────────────────────────────────────────

const PAGE_TITLE_MAP: Record<string, string> = {
  "/dispatch":   "Dispatch Console",
  "/shipments":  "Shipments",
  "/drivers":    "Drivers",
  "/box-orders": "Box Orders",
  "/compliance": "Compliance",
  "/fleet":      "Fleet",
  "/hubs":       "Hubs",
  "/carriers":   "Carriers",
  "/marketplace": "Marketplace",
  "/vendors":     "OmniDeliv Vendors",
  "/venues":      "Venues & Tables",
  "/promotions": "Promotions",
  "/finance":    "Finance Oversight",
  "/analytics":  "Analytics",
  "/ai-agents":  "AI Agents",
  "/automation": "Automation",
  "/alerts":     "Alerts",
  "/map":        "Map View",
  "/settings":   "Settings",
};

function getPageTitle(pathname: string): string {
  if (PAGE_TITLE_MAP[pathname]) return PAGE_TITLE_MAP[pathname];
  const match = Object.keys(PAGE_TITLE_MAP)
    .filter((k) => pathname.startsWith(k + "/"))
    .sort((a, b) => b.length - a.length)[0];
  return match ? PAGE_TITLE_MAP[match] : "Operations";
}

function formatUtcTime(date: Date): string {
  return date.toUTCString().replace(/.*(\d{2}:\d{2}:\d{2}).*/, "$1") + " UTC";
}

// ─── Sidebar Nav Item ─────────────────────────────────────────────────────────

function NavLink({
  item,
  isActive,
  collapsed,
}: {
  item: NavItem;
  isActive: boolean;
  collapsed: boolean;
}) {
  const Icon = item.icon;
  const cashLabel = useCashNavLabel();
  const label = item.href === CASH_PATH ? cashLabel : item.label;

  return (
    <Link
      href={item.href}
      className={cn(
        "group relative flex items-center gap-3 rounded-lg px-3 py-2.5 transition-all duration-200",
        "text-sm font-medium",
        isActive
          ? "text-purple-plasma bg-purple-surface"
          : "text-white/50 hover:text-white/80 hover:bg-glass-200"
      )}
      style={
        isActive
          ? {
              boxShadow:
                "inset 3px 0 0 #A855F7, 0 0 12px rgba(168,85,247,0.08)",
            }
          : undefined
      }
    >
      <Icon
        className={cn(
          "h-4 w-4 flex-shrink-0 transition-colors duration-200",
          isActive
            ? "text-purple-plasma"
            : "text-white/40 group-hover:text-white/70"
        )}
      />

      <AnimatePresence initial={false}>
        {!collapsed && (
          <motion.span
            initial={{ opacity: 0, width: 0 }}
            animate={{ opacity: 1, width: "auto" }}
            exit={{ opacity: 0, width: 0 }}
            transition={{ duration: 0.2, ease: [0.16, 1, 0.3, 1] }}
            className="flex flex-1 items-center justify-between overflow-hidden whitespace-nowrap"
          >
            <span>{label}</span>
            {item.badge !== undefined && (
              <span
                className="ml-auto flex h-4 min-w-4 items-center justify-center rounded-full px-1 text-2xs font-bold text-white"
                style={{
                  background: "#FF3B5C",
                  boxShadow: "0 0 6px rgba(255,59,92,0.5)",
                }}
              >
                {item.badge}
              </span>
            )}
          </motion.span>
        )}
      </AnimatePresence>

      {/* Badge in collapsed mode */}
      {collapsed && item.badge !== undefined && (
        <span
          className="absolute right-1.5 top-1.5 flex h-3.5 w-3.5 items-center justify-center rounded-full text-2xs font-bold text-white"
          style={{ background: "#FF3B5C", boxShadow: "0 0 5px rgba(255,59,92,0.5)" }}
        >
          {item.badge}
        </span>
      )}

      {/* Tooltip for collapsed state */}
      {collapsed && (
        <div
          className={cn(
            "pointer-events-none absolute left-full ml-3 z-50",
            "rounded-md border border-glass-border bg-canvas-100 px-2.5 py-1.5",
            "text-xs font-medium text-white/80 whitespace-nowrap",
            "opacity-0 group-hover:opacity-100 transition-opacity duration-150",
            "shadow-glass"
          )}
        >
          {label}
        </div>
      )}
    </Link>
  );
}

// ─── Layout ───────────────────────────────────────────────────────────────────

export default function DashboardLayout({ children }: DashboardLayoutProps) {
  const cashTitle = useCashNavLabel();
  const [collapsed, setCollapsed] = useState(false);
  const [mobileOpen, setMobileOpen] = useState(false);
  const [signingOut, setSigningOut] = useState(false);
  const [signOutFailed, setSignOutFailed] = useState(false);
  const [utcTime, setUtcTime] = useState(() => formatUtcTime(new Date()));
  const [alertCount, setAlertCount] = useState(0);
  const [systemOk, setSystemOk]     = useState(true);
  const pathname = usePathname();
  const routeTitle = getPageTitle(pathname);
  const { hasPermission, displayName, displayRole, loading: identityLoading } = usePermissions();
  const tTitle = useTranslations("stores");
  const pageTitle = /^\/stores(\/|$)/.test(pathname) ? tTitle("nav") : routeTitle;

  // Poll live alert count from AI-escalation + compliance queues (30s cadence).
  const checkAlerts = useCallback(async () => {
    try {
      const [ai, compliance] = await Promise.all([
        authFetch(`${API_BASE}/v1/agents/sessions/escalated`)
          .then((r) => (r.ok ? r.json() : null))
          .catch(() => null) as Promise<{ count?: number } | null>,
        // The queue sends no total; 100 rows is enough for the badge's "99+".
        authFetch(`${API_BASE}/api/v1/compliance/admin/queue?limit=100`)
          .then((r) => (r.ok ? r.json() : null))
          .catch(() => null) as Promise<{ data?: unknown[] } | null>,
      ]);
      setAlertCount((ai?.count ?? 0) + (compliance?.data?.length ?? 0));
    } catch {
      // Keep previous count on transient errors.
    }
  }, []);

  // Poll backend health — uses unauthenticated /health endpoint (60s cadence).
  const checkHealth = useCallback(async () => {
    try {
      const res = await fetch(`${API_BASE}/health`, { signal: AbortSignal.timeout(5_000) });
      setSystemOk(res.ok);
    } catch {
      setSystemOk(false);
    }
  }, []);

  useEffect(() => {
    checkAlerts();
    const id = setInterval(checkAlerts, 30_000);
    return () => clearInterval(id);
  }, [checkAlerts]);

  useEffect(() => {
    checkHealth();
    const id = setInterval(checkHealth, 60_000);
    return () => clearInterval(id);
  }, [checkHealth]);

  const visibleNavItems = identityLoading
    ? []
    : filterNav(NAV_ITEMS, hasPermission).map((item) =>
        item.href === "/stores" ? { ...item, label: tTitle("nav") } : item,
      );

  const initials = displayName
    .split(" ")
    .map((w) => w[0] ?? "")
    .slice(0, 2)
    .join("")
    .toUpperCase() || "OA";

  // Tick UTC clock
  useEffect(() => {
    const id = setInterval(() => setUtcTime(formatUtcTime(new Date())), 1000);
    return () => clearInterval(id);
  }, []);

  // Close mobile menu on route change
  useEffect(() => {
    setMobileOpen(false);
  }, [pathname]);

  async function handleSignOut() {
    setSigningOut(true);
    setSignOutFailed(false);
    if (await signOut()) return;
    setSigningOut(false);
    setSignOutFailed(true);
  }

  return (
    <div className="flex min-h-screen bg-canvas font-sans antialiased">
      {/* ── Mobile backdrop ──────────────────────────────────────────────── */}
      <AnimatePresence>
        {mobileOpen && (
          <motion.div
            key="backdrop"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.2 }}
            className="fixed inset-0 z-40 bg-black/60 backdrop-blur-sm md:hidden"
            onClick={() => setMobileOpen(false)}
          />
        )}
      </AnimatePresence>

      {signOutFailed && (
        <p
          role="alert"
          className="fixed bottom-32 left-3 z-[60] w-max max-w-[min(18rem,calc(100vw-1.5rem))] rounded-lg border border-red-signal/40 bg-canvas-100 px-3 py-2 text-xs text-red-signal shadow-glass"
        >
          Sign-out failed. You are still signed in. Try again.
        </p>
      )}

      {/* ── Sidebar ─────────────────────────────────────────────────────── */}
      <aside
        className={cn(
          "flex flex-shrink-0 flex-col overflow-hidden",
          "transition-all duration-[250ms] ease-[cubic-bezier(0.16,1,0.3,1)]",
          collapsed ? "w-16" : "w-60",
          // Mobile: fixed overlay, toggled by mobileOpen
          "fixed inset-y-0 left-0 z-50",
          mobileOpen ? "translate-x-0" : "-translate-x-full",
          // Desktop: always visible, in-flow
          "md:relative md:inset-auto md:z-auto md:translate-x-0",
        )}
        style={{
          background: "rgba(5, 8, 16, 0.97)",
          backdropFilter: "blur(24px)",
          WebkitBackdropFilter: "blur(24px)",
          borderRight: "1px solid rgba(255, 255, 255, 0.06)",
        }}
      >
        {/* ── OPS CONSOLE label + Logo ──────────────────────────────────── */}
        <div
          className={cn(
            "flex h-16 flex-shrink-0 flex-col justify-center border-b border-glass-border",
            collapsed ? "items-center px-0" : "px-5"
          )}
        >
          <AnimatePresence initial={false}>
            {!collapsed && (
              <motion.span
                initial={{ opacity: 0 }}
                animate={{ opacity: 1 }}
                exit={{ opacity: 0 }}
                transition={{ duration: 0.15 }}
                className="mb-0.5 font-mono text-2xs font-semibold tracking-[0.2em] text-amber-signal"
                style={{ textShadow: "0 0 8px rgba(255,171,0,0.4)" }}
              >
                OPS CONSOLE
              </motion.span>
            )}
          </AnimatePresence>

          <div className="flex items-center gap-2.5 min-w-0">
            {/* Icon mark */}
            <div
              className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg"
              style={{
                background: "linear-gradient(135deg, #A855F7 0%, #00E5FF 100%)",
                boxShadow: "0 0 14px rgba(168,85,247,0.40)",
              }}
            >
              <Zap className="h-4 w-4 text-white" strokeWidth={2.5} />
            </div>

            <AnimatePresence initial={false}>
              {!collapsed && (
                <motion.div
                  initial={{ opacity: 0, width: 0 }}
                  animate={{ opacity: 1, width: "auto" }}
                  exit={{ opacity: 0, width: 0 }}
                  transition={{ duration: 0.2 }}
                  className="overflow-hidden"
                >
                  <span className="whitespace-nowrap font-heading text-sm font-bold tracking-tight text-white">
                    LogisticOS
                  </span>
                </motion.div>
              )}
            </AnimatePresence>
          </div>
        </div>

        {/* ── Navigation ────────────────────────────────────────────────── */}
        <nav className="flex flex-1 flex-col gap-1 overflow-y-auto overflow-x-hidden p-3">
          {visibleNavItems.map((item) => (
            <NavLink
              key={item.href}
              item={item}
              isActive={
                pathname === item.href ||
                pathname.startsWith(item.href + "/")
              }
              collapsed={collapsed}
            />
          ))}
        </nav>

        {/* ── User section ──────────────────────────────────────────────── */}
        <div
          className={cn(
            "flex-shrink-0 border-t border-glass-border p-3",
            collapsed ? "flex flex-col items-center gap-2" : "space-y-2"
          )}
        >
          <div
            className={cn(
              "flex items-center gap-3 rounded-lg px-2 py-2",
              "bg-glass-100 transition-colors hover:bg-glass-200"
            )}
          >
            <div
              className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full text-xs font-bold text-white"
              style={{ background: "linear-gradient(135deg, #A855F7, #00E5FF)" }}
            >
              {initials}
            </div>
            <AnimatePresence initial={false}>
              {!collapsed && (
                <motion.div
                  initial={{ opacity: 0, width: 0 }}
                  animate={{ opacity: 1, width: "auto" }}
                  exit={{ opacity: 0, width: 0 }}
                  transition={{ duration: 0.2 }}
                  className="min-w-0 flex-1 overflow-hidden"
                >
                  <p className="truncate whitespace-nowrap text-xs font-medium text-white/80">
                    {identityLoading ? "Loading…" : displayName}
                  </p>
                  <p className="truncate whitespace-nowrap text-2xs text-white/40 font-mono">
                    {identityLoading ? "—" : displayRole}
                  </p>
                </motion.div>
              )}
            </AnimatePresence>
          </div>

          <button
            onClick={handleSignOut}
            disabled={signingOut}
            className={cn(
              "group flex w-full items-center gap-3 rounded-lg px-3 py-2",
              "text-xs text-white/40 transition-all hover:bg-red-surface hover:text-red-signal",
              "disabled:opacity-50",
              collapsed && "justify-center"
            )}
          >
            <LogOut className="h-3.5 w-3.5 flex-shrink-0" />
            <AnimatePresence initial={false}>
              {!collapsed && (
                <motion.span
                  initial={{ opacity: 0, width: 0 }}
                  animate={{ opacity: 1, width: "auto" }}
                  exit={{ opacity: 0, width: 0 }}
                  transition={{ duration: 0.2 }}
                  className="overflow-hidden whitespace-nowrap"
                >
                  Sign out
                </motion.span>
              )}
            </AnimatePresence>
          </button>
        </div>

        {/* ── Collapse toggle (desktop only) ────────────────────────────── */}
        <button
          onClick={() => setCollapsed((c) => !c)}
          className={cn(
            "absolute -right-3 top-[4.5rem] z-20 hidden md:flex",
            "h-6 w-6 items-center justify-center rounded-full",
            "border border-glass-border-bright bg-canvas-100 text-white/60",
            "transition-all hover:border-purple-plasma/50 hover:text-purple-plasma",
            "hover:shadow-[0_0_8px_rgba(168,85,247,0.4)]"
          )}
          aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
        >
          {collapsed ? (
            <ChevronRight className="h-3 w-3" />
          ) : (
            <ChevronLeft className="h-3 w-3" />
          )}
        </button>
      </aside>

      {/* ── Main content area ───────────────────────────────────────────── */}
      <div className="flex min-w-0 flex-1 flex-col">
        {/* ── Top header ────────────────────────────────────────────────── */}
        <header
          className="flex h-16 flex-shrink-0 items-center justify-between border-b border-glass-border px-4 md:px-6"
          style={{
            background: "rgba(5, 8, 16, 0.7)",
            backdropFilter: "blur(12px)",
            WebkitBackdropFilter: "blur(12px)",
          }}
        >
          {/* Hamburger (mobile) + Page title */}
          <div className="flex items-center gap-3">
            <button
              className="flex h-9 w-9 items-center justify-center rounded-lg border border-glass-border bg-glass-100 text-white/60 transition-all hover:bg-glass-200 hover:text-white/80 md:hidden"
              onClick={() => setMobileOpen((o) => !o)}
              aria-label="Toggle navigation"
            >
              {mobileOpen ? <X className="h-4 w-4" /> : <Menu className="h-4 w-4" />}
            </button>
            <motion.h1
              key={pageTitle}
              initial={{ opacity: 0, y: -6 }}
              animate={{ opacity: 1, y: 0 }}
              transition={{ duration: 0.25, ease: [0.16, 1, 0.3, 1] }}
              className="font-heading text-lg font-semibold text-white"
            >
              {pathname === CASH_PATH ? cashTitle : pageTitle}
            </motion.h1>
          </div>

          {/* Right controls — live status + UTC time */}
          <div className="flex items-center gap-4">
            {/* System health indicator — live from /health (60s poll) */}
            <div className="flex items-center gap-2">
              <span className="relative flex h-2 w-2">
                <span className={`absolute inline-flex h-full w-full animate-beacon rounded-full opacity-75 ${systemOk ? "bg-green-signal" : "bg-red-signal"}`} />
                <span className={`relative inline-flex h-2 w-2 rounded-full ${systemOk ? "bg-green-signal" : "bg-red-signal"}`} />
              </span>
              <span
                className={`text-xs font-medium hidden sm:block ${systemOk ? "text-green-signal" : "text-red-signal"}`}
                style={{ textShadow: systemOk ? "0 0 8px rgba(0,255,136,0.4)" : "0 0 8px rgba(255,59,92,0.4)" }}
              >
                {systemOk ? "System Operational" : "Degraded"}
              </span>
            </div>

            {/* Divider */}
            <div className="h-4 w-px bg-glass-border hidden sm:block" />

            {/* UTC time */}
            <span className="font-mono text-xs text-white/40 hidden sm:block tabular-nums">
              {utcTime}
            </span>

            {/* Notifications — count polled live every 30s from escalated + compliance queues */}
            <Link
              href="/alerts"
              className={cn(
                "relative flex h-9 w-9 items-center justify-center rounded-lg",
                "border border-glass-border bg-glass-100 text-white/50",
                "transition-all hover:border-purple-plasma/30 hover:bg-glass-200 hover:text-white/80"
              )}
              aria-label="Alerts"
            >
              <Bell className="h-4 w-4" />
              {alertCount > 0 && (
                <span
                  className="absolute -right-1 -top-1 flex h-4 min-w-[1rem] items-center justify-center rounded-full px-0.5 text-2xs font-bold text-white"
                  style={{
                    background: "#FF3B5C",
                    boxShadow: "0 0 8px rgba(255,59,92,0.6)",
                  }}
                >
                  {alertCount > 99 ? "99+" : alertCount}
                </span>
              )}
            </Link>
          </div>
        </header>

        {/* ── Page content ──────────────────────────────────────────────── */}
        <DriverRosterProvider>
          <main className="flex-1 overflow-auto bg-canvas p-4 md:p-6">
            <motion.div
              key={pathname}
              initial={{ opacity: 0, y: 8 }}
              animate={{ opacity: 1, y: 0 }}
              transition={{ duration: 0.3, ease: [0.16, 1, 0.3, 1] }}
            >
              {children}
            </motion.div>
          </main>
        </DriverRosterProvider>
      </div>
    </div>
  );
}
