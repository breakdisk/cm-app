/**
 * The way into the parcel booking. For a balikbayan box it first asks "Do you
 * need a box?" when a partner can bring packing to the sender. When that could
 * not be checked it says so, and the customer tries again or books. Otherwise,
 * and for everything else, it is the booking as it was.
 */
import React, { useEffect, useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useNetInfo } from '@react-native-community/netinfo';
import { BookingScreen } from '../booking/BookingScreen';
import { getPackingOffers } from '../../services/api/boxOrders';
import { getMyTenant } from '../../services/api/tenant';
import { COUNTRY_FOR_CURRENCY } from '../../services/api/move';
import { Button, Loading, Screen } from './ui';

/** Longer than this and the customer is told, not kept waiting. */
const ASK_WITHIN_MS = 5000;

async function packingOffered(prefill: any): Promise<boolean> {
  let country: string | undefined = prefill.from_country;
  if (!country) {
    const tenant = await getMyTenant();
    country = tenant.currency ? COUNTRY_FOR_CURRENCY[tenant.currency] : undefined;
  }
  if (!country) return false;
  const partners = await getPackingOffers({ country_code: country, city: prefill.from_city || undefined });
  return !!partners?.length;
}

type Next = 'ask' | 'book' | 'failed';

export function BookingEntry({ route }: { route?: any }) {
  const navigation = useNavigation<any>();
  const { isConnected } = useNetInfo();
  const params = route?.params;
  const box = params?.prefill?.kind === 'balikbayan';
  // Held with the request it answers, so a new request is asked again.
  const [answer, setAnswer] = useState<{ params: unknown; next: Next } | null>(null);
  const next = !box ? 'book' : answer && answer.params === params ? answer.next : null;

  useEffect(() => {
    if (next) return;
    if (isConnected === false) { setAnswer({ params, next: 'book' }); return; }
    let done = false;
    const settle = (value: Next) => {
      if (done) return;
      done = true;
      setAnswer({ params, next: value });
    };
    const timer = setTimeout(() => settle('failed'), ASK_WITHIN_MS);
    packingOffered(params.prefill)
      .then((yes) => settle(yes ? 'ask' : 'book'))
      .catch(() => settle('failed'));
    return () => { done = true; clearTimeout(timer); };
  }, [next, params, isConnected]);

  if (next === 'book') return <BookingScreen route={route} />;
  const book = () => setAnswer({ params, next: 'book' });
  // The question is shown only once it is known to be one.
  if (!next) {
    return <Screen title="Balikbayan box" sub="Checking if we can bring you packing…"><Loading /></Screen>;
  }
  if (next === 'failed') {
    return (
      <Screen title="Balikbayan box" sub="We could not check if a partner can bring you packing.">
        <Button label="Try again" onPress={() => setAnswer(null)} />
        <Button label="Continue, my box is ready" secondary onPress={book} />
      </Screen>
    );
  }
  return (
    <Screen title="Do you need a box?" sub="We can bring the packing to you first, and ship it when you are ready.">
      <Button label="Yes, bring me packing" onPress={() => navigation.navigate('BoxOrder', { prefill: params.prefill })} />
      <Button label="No, my box is ready" secondary onPress={book} />
      <Button label="My box orders" secondary onPress={() => navigation.navigate('BoxOrders')} />
    </Screen>
  );
}
