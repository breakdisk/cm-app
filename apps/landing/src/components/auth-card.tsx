/** The frame of the sign-in pages: grid background, name, glass card. */
export function AuthCard({ children }: { children: React.ReactNode }) {
  return (
    <main className="min-h-screen bg-[#050810] flex items-center justify-center px-4 py-8">
      <div
        aria-hidden="true"
        className="pointer-events-none fixed inset-0 opacity-30"
        style={{
          backgroundImage: "linear-gradient(rgba(0,229,255,0.04) 1px, transparent 1px), linear-gradient(90deg, rgba(0,229,255,0.04) 1px, transparent 1px)",
          backgroundSize:  "48px 48px",
        }}
      />
      <div className="relative w-full max-w-md min-w-0">
        <p className="mb-6 text-center text-lg font-bold tracking-tight font-heading text-white">CargoMarket</p>
        <div className="rounded-2xl border border-white/[0.08] bg-white/[0.03] backdrop-blur-xl p-6 sm:p-8 shadow-glass-lg break-words">
          {children}
        </div>
      </div>
    </main>
  );
}

export function Alert({ children }: { children: React.ReactNode }) {
  return (
    <div role="alert" className="mb-4 rounded-xl border border-red-500/20 bg-red-500/10 px-4 py-3 text-sm text-red-400">
      {children}
    </div>
  );
}
