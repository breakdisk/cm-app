/** A box booked for pickup: tracking number, QR code, delivery PIN. */
import React from 'react';
import { Text } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { AwbQRCode } from '../../components/AwbQRCode';
import { DeliveryPinCard } from '../../components/DeliveryPinCard';
import type { BoxOrderBox } from '../../services/api/boxOrders';
import { formatDay } from '../../utils/localDate';
import { Button, Card, Line, Screen, s } from './ui';

export function BoxConfirmed({ boxes, total, day, phone, byCard }: {
  boxes: BoxOrderBox[]; total: string; day: string; phone: string; byCard: boolean;
}) {
  const navigation = useNavigation<any>();
  return (
    <Screen title="Booking Confirmed!" sub="Your Balikbayan Box has been registered.">
      {boxes.map((b) => b.tracking_number && (
        <Card key={b.id} title="Tracking Number">
          <Text style={s.total}>{b.tracking_number}</Text>
          <AwbQRCode awb={b.tracking_number} size={200} accent="#A855F7" />
          {!!b.shipment_id && <DeliveryPinCard shipmentId={b.shipment_id} recipientPhone={phone} autoIssue />}
          <Button label="Track Pickup" secondary onPress={() => navigation.navigate('Collection', {
            awb: b.tracking_number, shipmentId: b.shipment_id ?? undefined, type: 'international',
          })} />
        </Card>
      ))}
      <Card>
        <Line label="Pickup day" value={formatDay(day)} />
        <Line total label={byCard ? 'Paid by card' : 'Pay cash at pickup'} value={total} />
      </Card>
      <Button label="Back to my box order" onPress={() => navigation.goBack()} />
    </Screen>
  );
}
