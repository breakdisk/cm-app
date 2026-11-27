"use client";

import { useState, useEffect, useRef, type ReactNode } from "react";
import { usePathname, useRouter } from "next/navigation";
import { clearAuthCache } from "@/lib/auth/auth-fetch";
import Link from "next/link";
import { motion, AnimatePresence } from "framer-motion";
import {
  LayoutDashboard,
  Package,
  Megaphone,
  BarChart3,
  CreditCard,
  Truck,
  Store,
  Settings,
  Bell,
  Search,
  ChevronLeft,
  ChevronRight,
  LogOut,
  Zap,
  Menu,
  X,
  Users,
  Users2,
  GitBranch, ShoppingBag, ClipboardList } from "lucide-react";
import { cn } from "@/lib/design-system/cn";
import { useBranding } from "@/lib/branding";
import { identityApi, type Me, type Tenant } from "@/lib/api/identity";
import { useHasStorefront } from "@/lib/api/storefront";

// ─── Types ────────────────────────────────────────────────────────────────────

interface NavItem {
  label: string;
  href: string;
  icon: React.ElementType;
  /** Only rendered when the login actually runs an OmniDeliv store. */
  requiresStorefront?: boolean;
  /** The mirror image: only rendered when the login runs *no* store yet. */
  requiresNoStorefront?: boolean;
}

interface DashboardLayoutProps {
  children: ReactNode;
}

// ─── Nav config ───────────────────────────────────────────────────────────────

const NAV_ITEMS: NavItem[] = [
  { label: "Overview",     href: "/",            icon: LayoutDashboard },
  { label: "Shipments",    href: "/shipments",   icon: Package },
  { label: "Marketplace",  href: "/marketplace", icon: Store },
  // Gated. The portal serves parcel merchants (who sell on their own Shopify
  // and use us for fulfilment) and OmniDeliv vendors (whose shop *is* here).
  // Only the second kind has a catalog, and showing the tab to the first only
  // ever produced "this login is not linked to a store".
  { label: "Storefront",   href: "/storefront",  icon: ShoppingBag, requiresStorefront: true },
  // The live order queue. Same gate as Storefront: only a vendor has one.
  // Its own entry rather than a tab inside Storefront because a kitchen
  // leaves this open all service, and burying it one click deep is how a
  // store ends up not watching it.
  { label: "Orders",       href: "/storefront/orders", icon: ClipboardList, requiresStorefront: true },
  // Venues are NOT here. They moved to the Admin portal: every venue route
  // needs `vendors:manage`, which rbac.rs withholds from `merchant` on purpose,
  // and a foodcourt venue spans many vendors that no single merchant owns.
  // The same page, before there is a store to manage. Gating "Storefront" on
  // owning one was right, but it left no way in at all: applying is the only
  // route to a vendor record, and the application form lived behind the tab
  // that being a vendor unlocks. Every store on the platform had been created
  // by hand in SQL. This is an invitation, not the empty state the comment
  // above rejects -- and it disappears the moment the application is in.
  { label: "Sell on OmniDeliv", href: "/storefront", icon: ShoppingBag, requiresNoStorefront: true },
  { label: "Customers",    href: "/customers",   icon: Users },
  { label: "Campaigns",    href: "/campaigns",   icon: Megaphone },
  { label: "Segments",     href: "/crm/segments",    icon: Users2 },
  { label: "Automations",  href: "/crm/automations", icon: Zap },
  { label: "Journeys",     href: "/crm/journeys",    icon: GitBranch },
  { label: "Analytics",    href: "/analytics",   icon: BarChart3 },
  { label: "Billing",      href: "/billing",     icon: CreditCard },
  // Fleet view removed — vehicles are tenant-ops concern, not merchant.
  // The page at /fleet is retained for now to avoid 404s on stale bookmarks;
  // delete in a follow-up once analytics confirm no inbound traffic.
  { label: "Settings",     href: "/settings",    icon: Settings },
];

// ─── Page title map ───────────────────────────────────────────────────────────

const PAGE_TITLE_MAP: Record<string, string> = {
  "/":             "Overview",
  "/shipments":    "Shipments",
  "/storefront/orders": "Orders",
  "/marketplace":  "Marketplace",
  "/storefront":   "Storefront",
  "/customers":    "Customers",
  "/campaigns":    "Campaigns",
  "/crm":          "CRM",
  "/crm/segments":    "Segments",
  "/crm/automations": "Automations",
  "/crm/journeys":    "Journeys",
  "/analytics":    "Analytics",
  "/billing":      "Billing",
  "/fleet":        "Fleet",
  "/settings":     "Settings",
};

function getPageTitle(pathname: string): string {
  // exact match first
  if (PAGE_TITLE_MAP[pathname]) return PAGE_TITLE_MAP[pathname];
  // prefix match for nested routes
  const match = Object.keys(PAGE_TITLE_MAP)
    .filter((k) => k !== "/" && pathname.startsWith(k))
    .sort((a, b) => b.length - a.length)[0];
  return match ? PAGE_TITLE_MAP[match] : "Dashboard";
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
          ? "text-cyan-neon bg-cyan-surface"
          : "text-white/50 hover:text-white/80 hover:bg-glass-200"
      )}
      style={
        isActive
          ? {
              boxShadow: "inset 3px 0 0 #00E5FF, 0 0 12px rgba(0,229,255,0.08)",
            }
          : undefined
      }
    >
      {/* Left border accent — shown via boxShadow above */}
      <Icon
        className={cn(
          "h-4 w-4 flex-shrink-0 transition-colors duration-200",
          isActive ? "text-cyan-neon" : "text-white/40 group-hover:text-white/70"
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
          {item.label}
        </div>
      )}
    </Link>
  );
}

// ─── Layout ───────────────────────────────────────────────────────────────────

// ── Static notification seed (replaced by real API when notification service is ready) ──
const NOTIF_SEED = [
  { id: "n1", title: "Delivery failed",       body: "CM-PH1-S0000845C — Ana Garcia, Taguig BGC",  time: "35m ago",  color: "#FF3B5C" },
  { id: "n2", title: "New booking",            body: "CM-PH1-B0000848F — Ahmad Hassan, Dubai → PH", time: "1h ago",   color: "#00E5FF" },
  { id: "n3", title: "Payment received",       body: "₱12,400 COD remitted for March batch",        time: "2h ago",   color: "#00FF88" },
  { id: "n4", title: "SLA breach risk",        body: "3 shipments at risk — ETA exceeded by 2h",    time: "3h ago",   color: "#FFAB00" },
];

export default function DashboardLayout({ children }: DashboardLayoutProps) {
  const [collapsed, setCollapsed] = useState(false);
  const [mobileOpen, setMobileOpen] = useState(false);
  const [signingOut, setSigningOut] = useState(false);
  const [showNotifications, setShowNotifications] = useState(false);
  const [readIds, setReadIds] = useState<Set<string>>(new Set());
  const [me, setMe] = useState<Me | null>(null);
  const [tenant, setTenant] = useState<Tenant | null>(null);
  const notifRef = useRef<HTMLDivElement>(null);
  const pathname = usePathname();
  const router   = useRouter();
  const pageTitle = getPageTitle(pathname);
  const { branding } = useBranding();

  // `null` while the check is in flight — the item stays hidden rather than
  // appearing and being retracted. One request, resolved before a user has
  // read the sidebar.
  const hasStorefront = useHasStorefront();
  const visibleNav = NAV_ITEMS.filter((item) => {
    if (item.requiresStorefront)   return hasStorefront === true;
    // Also hidden while `null`: a call to action that appears and is replaced
    // a moment later by a different label reads as a glitch.
    if (item.requiresNoStorefront) return hasStorefront === false;
    return true;
  });

  // ⌘K / Ctrl+K → jump to shipments search
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if ((e.metaKey || e.ctrlKey) && e.key === "k") {
        e.preventDefault();
        router.push("/shipments");
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [router]);

  // Load authenticated user + tenant; redirect draft tenants to setup wizard.
  useEffect(() => {
    identityApi.getMe().then(setMe).catch(() => {});
    identityApi.getTenant().then((t) => {
      setTenant(t);
      if (t.status === "draft") {
        router.replace("/setup");
      }
    }).catch(() => {});
  }, [router]);

  // Close notification panel when clicking outside
  useEffect(() => {
    function onClickOutside(e: MouseEvent) {
      if (notifRef.current && !notifRef.current.contains(e.target as Node)) {
        setShowNotifications(false);
      }
    }
    if (showNotifications) document.addEventListener("mousedown", onClickOutside);
    return () => document.removeEventListener("mousedown", onClickOutside);
  }, [showNotifications]);

  const unreadCount = NOTIF_SEED.filter(n => !readIds.has(n.id)).length;

  async function handleSignOut() {
    setSigningOut(true);
    try {
      // Basepath-aware — merchant portal lives under `/merchant` in prod.
      const match = window.location.pathname.match(/^\/(merchant|admin|customer|partner)(?=\/|$)/);
      const prefix = match ? match[0] : "";
      await fetch(`${prefix}/api/auth/signout`, {
        method:      "POST",
        credentials: "same-origin",
        cache:       "no-store",
      }).catch(() => { /* still clear client state even if the server call fails */ });
    } finally {
      clearAuthCache();
      // Redirect to the landing login. Full nav so the root app remounts
      // without any residual client state.
      window.location.href = "/login";
    }
  }

  return (
    <div className="flex min-h-screen bg-canvas font-sans antialiased">

      {/* ── Mobile overlay backdrop ──────────────────────────────────────── */}
      <AnimatePresence>
        {mobileOpen && (
          <motion.div
            key="backdrop"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.2 }}
            className="fixed inset-0 z-40 bg-black/70 backdrop-blur-sm md:hidden"
            onClick={() => setMobileOpen(false)}
          />
        )}
      </AnimatePresence>

      {/* ── Sidebar ─────────────────────────────────────────────────────── */}
      {/* Pure CSS aside — avoids Framer Motion inline-style transform conflict */}
      <aside
        className={cn(
          "flex flex-shrink-0 flex-col overflow-hidden",
          "transition-all duration-[250ms] ease-[cubic-bezier(0.16,1,0.3,1)]",
          // Width: CSS classes (no Framer Motion)
          collapsed ? "w-16" : "w-60",
          // Mobile: fixed overlay, slide in/out via translate
          "fixed inset-y-0 left-0 z-50",
          mobileOpen ? "translate-x-0" : "-translate-x-full",
          // Desktop: part of flow, always visible
          "md:relative md:inset-auto md:z-auto md:translate-x-0",
        )}
        style={{
          background: "rgba(5, 8, 16, 0.97)",
          backdropFilter: "blur(24px)",
          WebkitBackdropFilter: "blur(24px)",
          borderRight: "1px solid rgba(255, 255, 255, 0.06)",
        }}
      >
        {/* Mobile close button */}
        <button
          onClick={() => setMobileOpen(false)}
          className="absolute right-3 top-4 z-10 flex h-7 w-7 items-center justify-center rounded-lg border border-glass-border bg-glass-200 text-white/50 hover:text-white md:hidden"
          aria-label="Close menu"
        >
          <X className="h-3.5 w-3.5" />
        </button>
        {/* ── Logo ──────────────────────────────────────────────────────── */}
        <div
          className={cn(
            "flex h-16 flex-shrink-0 items-center border-b border-glass-border",
            collapsed ? "justify-center px-0" : "px-5"
          )}
        >
          <div className="flex items-center gap-2.5 min-w-0">
            {branding.logo_url ? (
              <>
                {/* eslint-disable-next-line @next/next/no-img-element */}
                <img
                  src={branding.logo_url}
                  alt={branding.display_name}
                  className="h-8 w-8 flex-shrink-0 rounded-lg object-contain"
                />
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
                        {branding.display_name}
                      </span>
                      <p className="whitespace-nowrap text-2xs text-white/30 font-mono uppercase tracking-widest">
                        Merchant
                      </p>
                    </motion.div>
                  )}
                </AnimatePresence>
              </>
            ) : (
              <>
                {/* eslint-disable-next-line @next/next/no-img-element */}
                <img
                  src={collapsed ? "/cargomarket-icon.png" : "/cargomarket-logo.png"}
                  alt="CargoMarket"
                  className={cn("flex-shrink-0 rounded-md bg-white", collapsed ? "h-8 w-8 object-cover object-left" : "h-8 w-auto")}
                />
                <AnimatePresence initial={false}>
                  {!collapsed && (
                    <motion.p
                      initial={{ opacity: 0 }}
                      animate={{ opacity: 1 }}
                      exit={{ opacity: 0 }}
                      transition={{ duration: 0.2 }}
                      className="whitespace-nowrap text-2xs text-white/30 font-mono uppercase tracking-widest"
                    >
                      Merchant
                    </motion.p>
                  )}
                </AnimatePresence>
              </>
            )}
          </div>
        </div>

        {/* ── Navigation ────────────────────────────────────────────────── */}
        <nav className="flex flex-1 flex-col gap-1 overflow-y-auto overflow-x-hidden p-3">
          {visibleNav.map((item) => (
            <NavLink
              key={item.href}
              item={item}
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
            {/* Avatar — initials derived from authenticated user */}
            <div
              className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full text-xs font-bold text-white"
              style={{ background: "linear-gradient(135deg, #00E5FF, #A855F7)" }}
            >
              {me
                ? `${me.first_name.charAt(0)}${me.last_name.charAt(0)}`.toUpperCase()
                : "·"}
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
                    {me ? `${me.first_name} ${me.last_name}` : "—"}
                  </p>
                  <p className="truncate whitespace-nowrap text-2xs text-white/40 font-mono">
                    {tenant?.name ?? "—"}
                  </p>
                </motion.div>
              )}
            </AnimatePresence>
          </div>

          {/* Sign out */}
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
            "absolute -right-3 top-[4.5rem] z-20",
            "hidden md:flex h-6 w-6 items-center justify-center rounded-full",
            "border border-glass-border-bright bg-canvas-100 text-white/60",
            "transition-all hover:border-cyan-neon/50 hover:text-cyan-neon hover:shadow-glow-sm-cyan"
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
          <div className="flex items-center gap-3">
            {/* Mobile hamburger */}
            <button
              onClick={() => setMobileOpen(true)}
              className="flex h-9 w-9 items-center justify-center rounded-lg border border-glass-border bg-glass-100 text-white/50 transition-all hover:bg-glass-200 hover:text-white/80 md:hidden"
              aria-label="Open menu"
            >
              <Menu className="h-4 w-4" />
            </button>

            {/* Page title */}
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

          {/* Right controls */}
          <div className="flex items-center gap-2 md:gap-3">
            {/* Search trigger */}
            <button
              onClick={() => router.push("/shipments")}
              className={cn(
                "flex h-9 items-center gap-2 rounded-lg border border-glass-border px-3",
                "bg-glass-100 text-xs text-white/40 transition-all",
                "hover:border-cyan-neon/30 hover:bg-glass-200 hover:text-white/70"
              )}
            >
              <Search className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">Search</span>
              <kbd className="hidden rounded bg-glass-300 px-1.5 py-0.5 font-mono text-2xs text-white/30 sm:inline">
                ⌘K
              </kbd>
            </button>

            {/* Notification bell */}
            <div ref={notifRef} className="relative">
              <button
                onClick={() => setShowNotifications(v => !v)}
                className={cn(
                  "relative flex h-9 w-9 items-center justify-center rounded-lg",
                  "border border-glass-border bg-glass-100 text-white/50",
                  "transition-all hover:border-cyan-neon/30 hover:bg-glass-200 hover:text-white/80"
                )}
                aria-label="Notifications"
              >
                <Bell className="h-4 w-4" />
                {unreadCount > 0 && (
                  <span
                    className="absolute -right-1 -top-1 flex h-4 w-4 items-center justify-center rounded-full text-2xs font-bold text-white"
                    style={{ background: "#FF3B5C", boxShadow: "0 0 8px rgba(255,59,92,0.6)" }}
                  >
                    {unreadCount}
                  </span>
                )}
              </button>

              {/* Notification panel */}
              <AnimatePresence>
                {showNotifications && (
                  <motion.div
                    initial={{ opacity: 0, y: -8, scale: 0.97 }}
                    animate={{ opacity: 1, y: 0,  scale: 1 }}
                    exit={{ opacity: 0, y: -8, scale: 0.97 }}
                    transition={{ duration: 0.18 }}
                    className="absolute right-0 top-11 z-50 w-80 rounded-xl border border-glass-border bg-canvas-100 shadow-glass backdrop-blur-md"
                  >
                    <div className="flex items-center justify-between border-b border-glass-border px-4 py-3">
                      <p className="text-xs font-semibold text-white">Notifications</p>
                      <button
                        onClick={() => setReadIds(new Set(NOTIF_SEED.map(n => n.id)))}
                        className="text-2xs text-white/40 hover:text-cyan-neon transition-colors"
                      >
                        Mark all read
                      </button>
                    </div>
                    <div className="flex flex-col divide-y divide-glass-border/50">
                      {NOTIF_SEED.map(n => {
                        const isRead = readIds.has(n.id);
                        return (
                          <button
                            key={n.id}
                            onClick={() => setReadIds(prev => new Set([...prev, n.id]))}
                            className="flex items-start gap-3 px-4 py-3 text-left transition-colors hover:bg-glass-100"
                          >
                            <span className="mt-1 h-2 w-2 flex-shrink-0 rounded-full" style={{ background: isRead ? "transparent" : n.color, boxShadow: isRead ? "none" : `0 0 6px ${n.color}` }} />
                            <div className="min-w-0">
                              <p className={`text-xs font-medium ${isRead ? "text-white/40" : "text-white"}`}>{n.title}</p>
                              <p className="mt-0.5 text-2xs font-mono text-white/30 truncate">{n.body}</p>
                              <p className="mt-1 text-2xs text-white/20">{n.time}</p>
                            </div>
                          </button>
                        );
                      })}
                    </div>
                  </motion.div>
                )}
              </AnimatePresence>
            </div>
          </div>
        </header>

        {/* ── Page content ──────────────────────────────────────────────── */}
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
      </div>
    </div>
  );
}
