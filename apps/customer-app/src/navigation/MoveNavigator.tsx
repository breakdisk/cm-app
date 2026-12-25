/**
 * "LogisticOS Move" — the consumer moving app from the mobile design handoff.
 *
 * One stack with Home as the only entry point (the design has no tab bar).
 * Shared screens — support, profile, invoices, the card-payment flow, the
 * parcel booking — are the
 * existing ones. Some of them navigate to "Tabs"; that name is kept here and
 * lands on Home.
 */
import { createNativeStackNavigator } from '@react-navigation/native-stack';
import { MoveHomeScreen } from '../screens/move/MoveHomeScreen';
import { MoveVoiceScreen } from '../screens/move/MoveVoiceScreen';
import { MoveThinkingScreen } from '../screens/move/MoveThinkingScreen';
import { MovePlanScreen } from '../screens/move/MovePlanScreen';
import { MoveBookedScreen } from '../screens/move/MoveBookedScreen';
import { MoveTrackScreen } from '../screens/move/MoveTrackScreen';
import { MoveChatScreen } from '../screens/move/MoveChatScreen';
import { MoveCancelScreen } from '../screens/move/MoveCancelScreen';
import { MoveCancelledScreen } from '../screens/move/MoveCancelledScreen';
import { MovePaymentsScreen } from '../screens/move/MovePaymentsScreen';
import { MoveRulesScreen } from '../screens/move/MoveRulesScreen';
import { MoveOffersScreen } from '../screens/move/MoveOffersScreen';
import { MoveInboxScreen } from '../screens/move/MoveInboxScreen';
import { MoveHomeSetScreen } from '../screens/move/home/MoveHomeSetScreen';
import { MoveHomeRoomsScreen } from '../screens/move/home/MoveHomeRoomsScreen';
import { MoveHomeRoomScreen } from '../screens/move/home/MoveHomeRoomScreen';
import { MoveHomeQuoteScreen } from '../screens/move/home/MoveHomeQuoteScreen';
import { MoveHomeScheduleScreen } from '../screens/move/home/MoveHomeScheduleScreen';
import { MoveHomeBookedScreen } from '../screens/move/home/MoveHomeBookedScreen';
import { MoveHomeJobScreen } from '../screens/move/home/MoveHomeJobScreen';
import { MoveHomeWaitlistScreen } from '../screens/move/home/MoveHomeWaitlistScreen';
import { M } from '../screens/move/theme';
import { SupportScreen } from '../screens/support/SupportScreen';
import { ProfileScreen } from '../screens/profile/ProfileScreen';
import { KYCScreen } from '../screens/auth/KYCScreen';
import { InvoiceDetailScreen } from '../screens/invoices/InvoiceDetailScreen';
import { NotificationsScreen } from '../screens/notifications/NotificationsScreen';
import { PaymentWebViewScreen } from '../screens/booking/PaymentWebView';
import { BookingConfirmationPendingScreen } from '../screens/booking/BookingConfirmationPending';
import { BookingEntry } from '../screens/boxes/BookingEntry';
import { BoxOrderScreen } from '../screens/boxes/BoxOrderScreen';
import { BoxOrdersScreen } from '../screens/boxes/BoxOrdersScreen';
import { BoxOrderDetailScreen } from '../screens/boxes/BoxOrderDetailScreen';
import { BoxReadyScreen } from '../screens/boxes/BoxReadyScreen';
import { BoxPaymentScreen } from '../screens/boxes/BoxPaymentScreen';
import { CollectionScreen } from '../screens/collection/CollectionScreen';
import { ReceiptScreen } from '../screens/history/ReceiptScreen';

const Stack = createNativeStackNavigator();

export function MoveNavigator() {
  return (
    <Stack.Navigator
      id="MoveStack"
      screenOptions={{ headerShown: false, contentStyle: { backgroundColor: M.ground }, animation: 'fade_from_bottom' }}
    >
      <Stack.Screen name="MoveHome" component={MoveHomeScreen} />
      <Stack.Screen name="MoveVoice" component={MoveVoiceScreen} options={{ animation: 'fade' }} />
      <Stack.Screen name="MoveThinking" component={MoveThinkingScreen} options={{ animation: 'fade' }} />
      <Stack.Screen name="MovePlan" component={MovePlanScreen} />
      <Stack.Screen name="MoveBooked" component={MoveBookedScreen} options={{ gestureEnabled: false }} />
      <Stack.Screen name="Track" component={MoveTrackScreen} />
      <Stack.Screen name="MoveChat" component={MoveChatScreen} />
      <Stack.Screen name="MoveCancel" component={MoveCancelScreen} />
      <Stack.Screen name="MoveCancelled" component={MoveCancelledScreen} options={{ gestureEnabled: false }} />
      <Stack.Screen name="MovePayments" component={MovePaymentsScreen} />
      <Stack.Screen name="Invoices" component={MovePaymentsScreen} />
      <Stack.Screen name="MoveRules" component={MoveRulesScreen} />
      <Stack.Screen name="MoveOffers" component={MoveOffersScreen} />
      <Stack.Screen name="MoveInbox" component={MoveInboxScreen} />
      {/* Whole-home moving: property → rooms → room → quote → dates → booked */}
      <Stack.Screen name="MoveHomeSet" component={MoveHomeSetScreen} />
      <Stack.Screen name="MoveHomeRooms" component={MoveHomeRoomsScreen} />
      <Stack.Screen name="MoveHomeRoom" component={MoveHomeRoomScreen} />
      <Stack.Screen name="MoveHomeQuote" component={MoveHomeQuoteScreen} />
      <Stack.Screen name="MoveHomeSchedule" component={MoveHomeScheduleScreen} />
      <Stack.Screen name="MoveHomeBooked" component={MoveHomeBookedScreen} options={{ gestureEnabled: false }} />
      <Stack.Screen name="MoveHomeJob" component={MoveHomeJobScreen} />
      <Stack.Screen name="MoveHomeWaitlist" component={MoveHomeWaitlistScreen} />
      <Stack.Screen name="Support" component={SupportScreen} />
      <Stack.Screen name="Profile" component={ProfileScreen} />
      <Stack.Screen name="KYC" component={KYCScreen} />
      <Stack.Screen name="InvoiceDetail" component={InvoiceDetailScreen} />
      <Stack.Screen name="Notifications" component={NotificationsScreen} />
      <Stack.Screen name="PaymentWebView" component={PaymentWebViewScreen} />
      <Stack.Screen name="BookingConfirmationPending" component={BookingConfirmationPendingScreen} />
      {/* Parcel, documents and balikbayan boxes: the courier booking, not a vehicle. */}
      <Stack.Screen name="Booking" component={BookingEntry} />
      <Stack.Screen name="BoxOrder" component={BoxOrderScreen} />
      <Stack.Screen name="BoxOrders" component={BoxOrdersScreen} />
      <Stack.Screen name="BoxOrderDetail" component={BoxOrderDetailScreen} />
      <Stack.Screen name="BoxReady" component={BoxReadyScreen} />
      <Stack.Screen name="BoxPayment" component={BoxPaymentScreen} />
      <Stack.Screen name="Collection" component={CollectionScreen} />
      <Stack.Screen name="Receipt" component={ReceiptScreen} />
      <Stack.Screen name="Tabs" component={MoveHomeScreen} />
    </Stack.Navigator>
  );
}
