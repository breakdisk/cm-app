import { cookies } from 'next/headers';
import { redirect } from 'next/navigation';
import { COOKIE_LOS_ACCESS } from '@/lib/auth/los-cookies';
import HubDetailClient from './HubDetailClient';

interface Props {
  params:      { hubId: string };
  searchParams: { tab?: string };
}

/**
 * Hub Detail — tabbed view for a single hub.
 *
 * Tabs:
 *   • Overview    — capacity, zones, manifest summary
 *   • Plan Load (3D) — 3-D Tetris bin-packing viewer (ConsolidationPageClient)
 *
 * Tab state is driven by ?tab= query param so URLs are bookmarkable.
 */
export default async function HubDetailPage({ params, searchParams }: Props) {
  const { hubId } = params;
  const cookieStore = cookies();
  const token = cookieStore.get(COOKIE_LOS_ACCESS)?.value ?? null;

  if (!token) {
    redirect('/login');
  }

  const initialTab =
    searchParams.tab === 'plan-load' || searchParams.tab === 'store-parcels' ? searchParams.tab : 'overview';

  return (
    <HubDetailClient hubId={hubId} token={token} initialTab={initialTab} />
  );
}

export function generateMetadata({ params }: { params: { hubId: string } }) {
  return { title: `Hub ${params.hubId.slice(0, 8)} — Detail` };
}
