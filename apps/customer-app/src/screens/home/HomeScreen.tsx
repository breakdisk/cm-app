import React from 'react';
import { ScrollView, View, Text, Animated, ActivityIndicator, Pressable } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useAppSelector } from '../../store/hooks';
import { useShipments } from '../../hooks/useShipments';
import { COLORS } from '../../utils/colors';
import { useFadeInUp } from '../../hooks/useAnimation';
import QuickActionButton from './QuickActionButton';
import RecentShipmentCard from './RecentShipmentCard';
import LoyaltyBanner from './LoyaltyBanner';
import { usePoints } from '../../hooks/usePoints';
import { useBoxOrdersSupported } from '../boxes/useBoxOrdersSupported';
import { parcelPrefill } from '../move/parcelIntent';

export function HomeScreen({ navigation }: any) {
  const insets = useSafeAreaInsets();
  const auth = useAppSelector(state => state.auth);

  // Triggers the /v1/shipments fetch and populates Redux. Previously the
  // HomeScreen read state.shipments.list directly without ever driving the
  // fetch, so first-time visitors saw an empty "Recent Shipments" section
  // even if they had live bookings. Hook is idempotent via Redux.
  const { list: shipments, loading } = useShipments({ limit: 5 });
  const recentShipments = shipments.slice(0, 3);

  const headerAnim    = useFadeInUp(0);
  const actionsAnim   = useFadeInUp(100);
  const { points, failed: pointsFailed } = usePoints(navigation);
  const shipmentsAnim = useFadeInUp(200);
  const boxOrders = useBoxOrdersSupported();

  return (
    <ScrollView
      style={{ flex: 1, backgroundColor: COLORS.CANVAS }}
      contentContainerStyle={{ padding: 16, paddingBottom: 40 }}
      showsVerticalScrollIndicator={false}
    >
      {/* Header */}
      <Animated.View style={[headerAnim, { marginBottom: 24 }]}>
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
          <View>
            <Text style={{ color: COLORS.TEXT_SECONDARY, fontSize: 14 }}>Welcome back</Text>
            <Text style={{ color: COLORS.TEXT_PRIMARY, fontSize: 24, fontWeight: '700', marginTop: 4 }}>
              {auth.name || 'Customer'}
            </Text>
          </View>
          <Pressable
            onPress={() => navigation.navigate('Notifications')}
            hitSlop={12}
            style={({ pressed }) => ({
              width: 40, height: 40, borderRadius: 20,
              backgroundColor: 'rgba(255,255,255,0.05)',
              borderWidth: 1, borderColor: 'rgba(255,255,255,0.08)',
              alignItems: 'center', justifyContent: 'center',
              opacity: pressed ? 0.7 : 1,
            })}
          >
            <Ionicons name="notifications-outline" size={20} color={COLORS.TEXT_PRIMARY} />
          </Pressable>
        </View>
      </Animated.View>

      {/* Loyalty Banner — taps jump to Profile where the full loyalty view lives */}
      <LoyaltyBanner
        points={points}
        failed={pointsFailed}
        onPress={() => navigation.navigate('Profile')}
      />

      {/* Quick Actions */}
      <Animated.View style={[actionsAnim, { marginTop: 24, marginBottom: 24 }]}>
        <Text style={{ color: COLORS.TEXT_PRIMARY, fontSize: 14, fontWeight: '600', marginBottom: 12 }}>Quick Actions</Text>
        <View style={{ display: 'flex', flexDirection: 'row', flexWrap: 'wrap', gap: 12 }}>
          <View style={{ width: '48%' }}>
            <QuickActionButton icon="add-box"       label="Book New"  onPress={() => navigation.navigate('Book')}    />
          </View>
          <View style={{ width: '48%' }}>
            <QuickActionButton icon="calculate"     label="Get Quote" onPress={() => navigation.navigate('Quote')}   />
          </View>
          <View style={{ width: '48%' }}>
            <QuickActionButton icon="location-on"   label="Track"     onPress={() => navigation.navigate('Track')}   />
          </View>
          <View style={{ width: '48%' }}>
            <QuickActionButton icon="history"       label="History"   onPress={() => navigation.navigate('History')} />
          </View>
          <View style={{ width: '48%' }}>
            <QuickActionButton icon="support-agent" label="Support"   onPress={() => navigation.navigate('Support')} />
          </View>
          {boxOrders && (
            <View style={{ width: '48%' }}>
              {/* The booking asks first whether packing is needed. */}
              <QuickActionButton icon="all-inbox" label="Balikbayan Box"
                onPress={() => navigation.navigate('Book', { prefill: parcelPrefill('balikbayan', { from: '', to: '' }) })} />
            </View>
          )}
          {boxOrders && (
            <View style={{ width: '48%' }}>
              <QuickActionButton icon="inventory" label="My Box Orders" onPress={() => navigation.navigate('BoxOrders')} />
            </View>
          )}
        </View>
      </Animated.View>

      {/* Recent Shipments */}
      <Animated.View style={shipmentsAnim}>
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', marginBottom: 12 }}>
          <Text style={{ color: COLORS.TEXT_PRIMARY, fontSize: 14, fontWeight: '600' }}>Recent Shipments</Text>
          {shipments.length > recentShipments.length && (
            <Pressable onPress={() => navigation.navigate('History')}>
              <Text style={{ color: COLORS.CYAN, fontSize: 12 }}>See all →</Text>
            </Pressable>
          )}
        </View>

        {loading && shipments.length === 0 ? (
          <View style={{ paddingVertical: 24, alignItems: 'center' }}>
            <ActivityIndicator color={COLORS.CYAN} />
          </View>
        ) : recentShipments.length === 0 ? (
          <View
            style={{
              paddingVertical: 28,
              paddingHorizontal: 16,
              borderRadius: 16,
              borderWidth: 1,
              borderColor: 'rgba(255,255,255,0.08)',
              backgroundColor: 'rgba(255,255,255,0.03)',
              alignItems: 'center',
            }}
          >
            <Text style={{ color: COLORS.TEXT_PRIMARY, fontSize: 14, fontWeight: '600' }}>No shipments yet</Text>
            <Text style={{ color: COLORS.TEXT_SECONDARY, fontSize: 12, marginTop: 4, textAlign: 'center' }}>
              Book your first shipment to get started.
            </Text>
            <Pressable
              onPress={() => navigation.navigate('Book')}
              style={({ pressed }) => ({
                marginTop: 12,
                paddingHorizontal: 16,
                paddingVertical: 8,
                borderRadius: 10,
                backgroundColor: 'rgba(0,229,255,0.12)',
                opacity: pressed ? 0.7 : 1,
              })}
            >
              <Text style={{ color: COLORS.CYAN, fontSize: 13, fontWeight: '600' }}>Book Now</Text>
            </Pressable>
          </View>
        ) : (
          recentShipments.map((shipment) => (
            <View key={shipment.awb} style={{ marginBottom: 12 }}>
              <RecentShipmentCard
                shipment={shipment}
                onPress={() => navigation.navigate('Collection', {
                  awb: shipment.awb,
                  shipmentId: shipment.id,
                  type: shipment.type,
                })}
              />
            </View>
          ))
        )}
      </Animated.View>
    </ScrollView>
  );
}

export default HomeScreen;
