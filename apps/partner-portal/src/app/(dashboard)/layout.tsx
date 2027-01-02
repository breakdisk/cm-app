"use client";

import { useState, type ReactNode } from "react";
import { usePathname } from "next/navigation";
import Link from "next/link";
import { signOut } from "@/lib/auth/sign-out";
import { motion, AnimatePresence } from "framer-motion";
import {
  LayoutDashboard,
  Target,
  DollarSign,
  Tag,
  ClipboardList,
  Settings,
  ChevronLeft,
  ChevronRight,
  LogOut,
  Zap,
  Menu,
  X,
  Users,
  PackagePlus,
  PackageOpen,
  Store,
  Clock,
  ShieldOff,
  BadgeCheck,
} from "lucide-react";
import { useTranslations } from "next-intl";
import { cn } from "@/lib/design-system/cn";
import { NeonBadge } from "@/components/ui/neon-badge";
import { CarrierProvider, useCarrier } from "@/contexts/carrier-context";
import { useBranding } from "@/lib/branding";
import { isOpenRoute } from "@/lib/api/partner-services";
import { FOCUS } from "@/components/store/ui";

// ─── Types ────────────────────────────────────────────────────────────────────

interface NavItem {
  label: string;
  href: string;
  icon: React.ElementType;
}

interface DashboardLayoutProps {
  children: ReactNode;
}

// ─── Nav config ───────────────────────────────────────────────────────────────

const NAV_ITEMS: NavItem[] = [
  { label: "Overview",      href: "/",            icon: LayoutDashboard },
  { label: "New Orders",    href: "/orders",      icon: PackagePlus },
  { label: "Box Orders",    href: "/box-orders",  icon: PackageOpen },
  { label: "Marketplace",   href: "/marketplace", icon: Store },
  { label: "SLA Dashboard", href: "/sla",         icon: Target },
  { label: "Payouts",       href: "/payouts",     icon: DollarSign },
  { label: "Rate Cards",    href: "/rates",       icon: Tag },
  { label: "Manifests",     href: "/manifests",   icon: ClipboardList },
  { label: "Drivers",       href: "/drivers",     icon: Users },
  // The label of this one comes from the messages.
  { label: "Services",      href: "/services",    icon: BadgeCheck },
  { label: "Settings",      href: "/settings",    icon: Settings },
];

// ─── Page title map ───────────────────────────────────────────────────────────

const PAGE_TITLE_MAP: Record<string, string> = {
  "/":            "Overview",
  "/orders":      "New Orders",
  "/box-orders":  "Box Orders",
  "/marketplace": "Marketplace",
  "/sla":         "SLA Dashboard",
  "/payouts":     "Payouts",
  "/rates":       "Rate Cards",
  "/manifests":   "Manifests",
  "/drivers":     "Drivers",
  "/settings":    "Settings",
};

function getPageTitle(pathname: string): string {
  if (PAGE_TITLE_MAP[pathname]) return PAGE_TITLE_MAP[pathname];
  const match = Object.keys(PAGE_TITLE_MAP)
    .filter((k) => k !== "/" && pathname.startsWith(k + "/"))
    .sort((a, b) => b.length - a.length)[0];
  return match ? PAGE_TITLE_MAP[match] : "Partner Portal";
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

  return (
    <Link
      href={item.href}
      className={cn(
        "group relative flex items-center gap-3 rounded-lg px-3 py-2.5 transition-all duration-200",
        "text-sm font-medium",
        isActive
          ? "text-green-signal bg-green-surface shadow-[inset_3px_0_0_#00FF88,0_0_12px_rgba(0,255,136,0.08)] rtl:shadow-[inset_-3px_0_0_#00FF88,0_0_12px_rgba(0,255,136,0.08)]"
          : "text-white/50 hover:text-white/80 hover:bg-glass-200"
      )}
    >
      <Icon
        className={cn(
          "h-4 w-4 flex-shrink-0 transition-colors duration-200",
          isActive ? "text-green-signal" : "text-white/40 group-hover:text-white/70"
        )}
      />

      <AnimatePresence initial={false}>
        {!collapsed && (
          <motion.span
            initial={{ opacity: 0, width: 0 }}
            animate={{ opacity: 1, width: "auto" }}
            exit={{ opacity: 0, width: 0 }}
            transition={{ duration: 0.2, ease: [0.16, 1, 0.3, 1] }}
            className="overflow-hidden whitespace-nowrap"
          >
            {item.label}
          </motion.span>
        )}
      </AnimatePresence>

      {collapsed && (
        <div
          className={cn(
            "pointer-events-none absolute start-full ms-3 z-50",
            "rounded-md border border-glass-border bg-canvas-100 px-2.5 py-1.5",
            "text-xs font-medium text-white/80 whitespace-nowrap",
            "opacity-0 group-hover:opacity-100 transition-opacity duration-150",
            "shadow-glass"
          )}
        >
          {item.label}
        </div>
      )}
    </Link>
  );
}

// ─── Status gate screens (D) ──────────────────────────────────────────────────

function PendingVerificationScreen() {
  const t = useTranslations("services");
  return (
    <div className="flex flex-1 flex-col items-center justify-center p-8 text-center">
      <motion.div
        initial={{ opacity: 0, scale: 0.95 }}
        animate={{ opacity: 1, scale: 1 }}
        transition={{ duration: 0.4, ease: [0.16, 1, 0.3, 1] }}
        className="max-w-md space-y-5"
      >
        <div
          className="mx-auto flex h-16 w-16 items-center justify-center rounded-full border border-amber-signal/30"
          style={{ background: "rgba(255, 171, 0, 0.08)", boxShadow: "0 0 24px rgba(255,171,0,0.15)" }}
        >
          <Clock className="h-7 w-7 text-amber-signal" />
        </div>

        <div>
          <h2 className="font-heading text-xl font-bold text-white">Pending Verification</h2>
          <p className="mt-2 text-sm text-white/50">
            Your carrier profile is under review by our operations team.
            You will be notified at your registered contact email once your
            account is activated.
          </p>
        </div>

        <div
          className="rounded-xl border border-amber-signal/20 p-4 text-start"
          style={{ background: "rgba(255,171,0,0.04)" }}
        >
          <p className="text-xs font-semibold text-amber-signal uppercase tracking-wider mb-2">
            While you wait
          </p>
          <ul className="space-y-1.5 text-xs text-white/50 font-mono">
            <li>• <Link href="/services" className={cn("inline-flex min-h-[44px] items-center text-amber-signal underline underline-offset-2", FOCUS)}>{t("pendingLink")}</Link></li>
            <li>• Visit <Link href="/settings" className="text-amber-signal/80 hover:text-amber-signal underline underline-offset-2">Settings</Link> to complete your carrier profile</li>
            <li>• Prepare your rate cards for the rates page</li>
            <li>• Contact your account manager to expedite review</li>
          </ul>
        </div>

        <p className="text-2xs text-white/25 font-mono">
          Status: <span className="text-amber-signal">pending_verification</span>
        </p>
      </motion.div>
    </div>
  );
}

function SuspendedScreen() {
  return (
    <div className="flex flex-1 flex-col items-center justify-center p-8 text-center">
      <motion.div
        initial={{ opacity: 0, scale: 0.95 }}
        animate={{ opacity: 1, scale: 1 }}
        transition={{ duration: 0.4, ease: [0.16, 1, 0.3, 1] }}
        className="max-w-md space-y-5"
      >
        <div
          className="mx-auto flex h-16 w-16 items-center justify-center rounded-full border border-red-signal/30"
          style={{ background: "rgba(239, 68, 68, 0.08)", boxShadow: "0 0 24px rgba(239,68,68,0.15)" }}
        >
          <ShieldOff className="h-7 w-7 text-red-signal" />
        </div>

        <div>
          <h2 className="font-heading text-xl font-bold text-white">Account Suspended</h2>
          <p className="mt-2 text-sm text-white/50">
            Your carrier account has been suspended. New shipment allocations
            are paused. Please contact your account manager to resolve the issue
            and restore access.
          </p>
        </div>

        <p className="text-2xs text-white/25 font-mono">
          Status: <span className="text-red-signal">suspended</span>
        </p>
      </motion.div>
    </div>
  );
}

// ─── Inner layout (consumes CarrierContext) ───────────────────────────────────

function DashboardLayoutInner({ children }: DashboardLayoutProps) {
  const [collapsed,   setCollapsed]   = useState(false);
  const [mobileOpen,  setMobileOpen]  = useState(false);
  const [signingOut,  setSigningOut]  = useState(false);
  const [signOutFailed, setSignOutFailed] = useState(false);
  const pathname  = usePathname();
  const t = useTranslations("services");
  const pageTitle = pathname === "/services" ? t("nav") : getPageTitle(pathname);

  const { carrier, loading: carrierLoading } = useCarrier();
  const { branding } = useBranding();

  // Carrier-derived display values (fall back gracefully while loading).
  const carrierName = carrier?.name ?? "Partner Portal";
  const onTimeRate  = carrier
    ? (carrier.total_shipments > 0
        ? ((carrier.on_time_count / carrier.total_shipments) * 100).toFixed(1) + "%"
        : "—")
    : "—";

  // ── D: Status gate ────────────────────────────────────────────────────────
  // A partner that is not active keeps the pages it needs to become so.
  const isGated = !carrierLoading && carrier !== null && !isOpenRoute(pathname, carrier.status);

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
          "fixed inset-y-0 start-0 z-50 border-e border-[rgba(255,255,255,0.06)]",
          mobileOpen ? "translate-x-0" : "-translate-x-full rtl:translate-x-full",
          "md:relative md:inset-auto md:z-auto md:translate-x-0 md:rtl:translate-x-0",
        )}
        style={{
          background: "rgba(5, 8, 16, 0.97)",
          backdropFilter: "blur(24px)",
          WebkitBackdropFilter: "blur(24px)",
        }}
      >
        {/* ── Carrier name + portal badge ────────────────────────────── */}
        <div
          className={cn(
            "flex h-16 flex-shrink-0 flex-col justify-center border-b border-glass-border",
            collapsed ? "items-center px-0" : "px-5"
          )}
        >
          <div className="flex items-center gap-2.5 min-w-0">
            {branding.logo_url ? (
              // eslint-disable-next-line @next/next/no-img-element
              <img
                src={branding.logo_url}
                alt={branding.display_name}
                className="h-8 w-8 flex-shrink-0 rounded-lg object-contain"
              />
            ) : (
              <div
                className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg"
                style={{
                  background:
                    "linear-gradient(135deg, var(--brand-accent) 0%, var(--brand-primary) 100%)",
                  boxShadow: "0 0 14px rgba(0,255,136,0.35)",
                }}
              >
                <Zap className="h-4 w-4 text-canvas" strokeWidth={2.5} />
              </div>
            )}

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
                    {carrierLoading ? (
                      <span className="inline-block h-3 w-24 animate-pulse rounded bg-glass-300" />
                    ) : (
                      carrierName
                    )}
                  </span>
                  <div className="mt-0.5">
                    <NeonBadge variant="green" className="text-2xs">
                      Partner Portal
                    </NeonBadge>
                  </div>
                </motion.div>
              )}
            </AnimatePresence>
          </div>
        </div>

        {/* ── Navigation ────────────────────────────────────────────────── */}
        <nav className="flex flex-1 flex-col gap-1 overflow-y-auto overflow-x-hidden p-3">
          {NAV_ITEMS.map((item) => (
            <NavLink
              key={item.href}
              item={item.href === "/services" ? { ...item, label: t("nav") } : item}
              isActive={
                item.href === "/"
                  ? pathname === "/"
                  : pathname === item.href || pathname.startsWith(item.href + "/")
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
              className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full text-xs font-bold text-canvas"
              style={{ background: "linear-gradient(135deg, var(--brand-accent), var(--brand-primary))" }}
            >
              {carrier?.code?.slice(0, 2).toUpperCase() ?? "—"}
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
                    {carrier?.contact_email ?? "—"}
                  </p>
                  <p className="truncate whitespace-nowrap text-2xs text-white/40 font-mono">
                    {carrier?.code ?? "Partner"}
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
            "absolute -end-3 top-[4.5rem] z-20 hidden md:flex",
            "h-6 w-6 items-center justify-center rounded-full",
            "border border-glass-border-bright bg-canvas-100 text-white/60",
            "transition-all hover:border-green-signal/50 hover:text-green-signal",
            "hover:shadow-[0_0_8px_rgba(0,255,136,0.4)]"
          )}
          aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
        >
          {collapsed ? <ChevronRight className="h-3 w-3 rtl:rotate-180" /> : <ChevronLeft className="h-3 w-3 rtl:rotate-180" />}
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
              {pageTitle}
            </motion.h1>
          </div>

          {/* Right — live SLA rate from carrier context */}
          <div className="flex items-center gap-3">
            <div className="hidden items-center gap-2 sm:flex">
              <span className="text-xs text-white/40">SLA Rate</span>
              <span
                className="font-mono text-sm font-bold text-green-signal"
                style={{ textShadow: "0 0 8px rgba(0,255,136,0.4)" }}
              >
                {onTimeRate}
              </span>
            </div>
            <div className="h-4 w-px bg-glass-border hidden sm:block" />
            {carrier?.status === "pending_verification" ? (
              <NeonBadge variant="amber">Pending</NeonBadge>
            ) : carrier?.status === "suspended" ? (
              <NeonBadge variant="red">Suspended</NeonBadge>
            ) : (
              <NeonBadge variant="green" dot pulse>Active</NeonBadge>
            )}
          </div>
        </header>

        {/* ── Page content (or status gate) ─────────────────────────────── */}
        <main className="flex flex-1 flex-col overflow-auto bg-canvas">
          {isGated ? (
            carrier?.status === "pending_verification" ? (
              <PendingVerificationScreen />
            ) : (
              <SuspendedScreen />
            )
          ) : (
            <div className="p-4 md:p-6">
              <motion.div
                key={pathname}
                initial={{ opacity: 0, y: 8 }}
                animate={{ opacity: 1, y: 0 }}
                transition={{ duration: 0.3, ease: [0.16, 1, 0.3, 1] }}
              >
                {children}
              </motion.div>
            </div>
          )}
        </main>
      </div>
    </div>
  );
}

// ─── Root layout export ───────────────────────────────────────────────────────

export default function DashboardLayout({ children }: DashboardLayoutProps) {
  return (
    <CarrierProvider>
      <DashboardLayoutInner>{children}</DashboardLayoutInner>
    </CarrierProvider>
  );
}
