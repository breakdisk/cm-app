/**
 * Everything the Move home used to spread across five header icons, in one
 * sheet under the account button: money (payments, offers), help (support,
 * coverage and rules) and the account itself. The inbox stays in the header
 * on its own because it carries the unread badge.
 */
import React from 'react';
import { Modal, Pressable, StyleSheet, Text, View } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { HEADING, M } from './theme';

type IconName = React.ComponentProps<typeof Ionicons>['name'];

export interface MenuItem {
  icon: IconName;
  title: string;
  meta: string;
  route: string;
}

export interface MenuGroup {
  label: string;
  items: MenuItem[];
}

/** The groups, in the order they show. Exported for the test. */
export const MENU_GROUPS: MenuGroup[] = [
  {
    label: 'Money',
    items: [
      { icon: 'wallet-outline', title: 'Payments', meta: 'Invoices and receipts', route: 'MovePayments' },
      { icon: 'pricetags-outline', title: 'Offers', meta: 'Promo codes and referrals', route: 'MoveOffers' },
    ],
  },
  {
    label: 'Help',
    items: [
      { icon: 'chatbubble-ellipses-outline', title: 'Support', meta: 'Chat with us about a move', route: 'Support' },
      { icon: 'shield-checkmark-outline', title: 'Coverage and rules', meta: "What's covered, what can't be moved", route: 'MoveRules' },
    ],
  },
  {
    label: 'You',
    items: [
      { icon: 'person-circle-outline', title: 'Account', meta: 'Profile and settings', route: 'Profile' },
    ],
  },
];

export function MoveMenuSheet({ visible, onClose, onOpen }: {
  visible: boolean;
  onClose: () => void;
  onOpen: (route: string) => void;
}) {
  const insets = useSafeAreaInsets();
  return (
    <Modal visible={visible} transparent animationType="slide" statusBarTranslucent navigationBarTranslucent onRequestClose={onClose}>
      <Pressable style={s.scrim} onPress={onClose} accessibilityRole="button" accessibilityLabel="Close the menu" />
      <View style={[s.sheet, { paddingBottom: insets.bottom + 16 }]} accessibilityViewIsModal>
        <View style={s.grabber} />
        {MENU_GROUPS.map((group) => (
          <View key={group.label} style={s.group}>
            <Text style={s.groupLabel}>{group.label.toUpperCase()}</Text>
            <View style={s.panel}>
              {group.items.map((item, i) => (
                <Pressable
                  key={item.route}
                  onPress={() => { onClose(); onOpen(item.route); }}
                  accessibilityRole="button"
                  accessibilityLabel={`${item.title}. ${item.meta}`}
                  style={({ pressed }) => [s.row, i > 0 && s.rowDivider, pressed && s.rowPressed]}
                >
                  <View style={s.rowIcon}><Ionicons name={item.icon} size={18} color={M.accent} /></View>
                  <View style={{ flex: 1 }}>
                    <Text style={s.rowTitle} numberOfLines={1}>{item.title}</Text>
                    <Text style={s.rowMeta} numberOfLines={2}>{item.meta}</Text>
                  </View>
                  <Ionicons name="chevron-forward" size={16} color={M.faint} />
                </Pressable>
              ))}
            </View>
          </View>
        ))}
      </View>
    </Modal>
  );
}

const s = StyleSheet.create({
  scrim:      { flex: 1, backgroundColor: 'rgba(0,0,0,0.55)' },
  // Solid, not M.sheet: on Android the 96% sheet let the home's text show through the rows.
  sheet:      { backgroundColor: '#0C1016', borderTopLeftRadius: 24, borderTopRightRadius: 24, borderWidth: 1, borderColor: M.hairlineStrong, paddingHorizontal: 20, paddingTop: 10 },
  grabber:    { alignSelf: 'center', width: 40, height: 4, borderRadius: 2, backgroundColor: M.hairlineStrong, marginBottom: 8 },
  group:      { marginTop: 14 },
  groupLabel: { fontSize: 11, letterSpacing: 1.6, color: M.label, marginBottom: 8, fontFamily: HEADING },
  panel:      { borderRadius: 16, borderWidth: 1, borderColor: M.hairline, backgroundColor: M.panel, overflow: 'hidden' },
  row:        { flexDirection: 'row', alignItems: 'center', gap: 12, paddingHorizontal: 14, minHeight: 60, paddingVertical: 10 },
  rowDivider: { borderTopWidth: 1, borderTopColor: M.hairline },
  rowPressed: { backgroundColor: M.panelStrong },
  rowIcon:    { width: 34, height: 34, borderRadius: 10, alignItems: 'center', justifyContent: 'center', backgroundColor: M.accentTint },
  rowTitle:   { fontSize: 15, fontWeight: '600', color: M.ink },
  rowMeta:    { marginTop: 2, fontSize: 12, color: M.muted },
});
