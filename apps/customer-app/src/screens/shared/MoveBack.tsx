/**
 * The Move top bar's back chevron, for the shared screens (Support, Account)
 * that the Move app pushes onto its stack. Those screens are tabs in the
 * default build, with nothing to go back to, so it renders only in Move and
 * only when there is a screen behind.
 */
import React from 'react';
import { Pressable, StyleSheet } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useNavigation } from '@react-navigation/native';
import { T } from './screenTheme';

export function MoveBack() {
  const navigation = useNavigation<any>();
  if (!T.isMove || !navigation.canGoBack()) return null;
  return (
    <Pressable
      onPress={() => navigation.goBack()}
      hitSlop={6}
      accessibilityRole="button"
      accessibilityLabel="Back"
      style={({ pressed }) => [st.back, pressed && { opacity: 0.6 }]}
    >
      <Ionicons name="chevron-back" size={22} color="rgba(242,246,250,0.8)" />
    </Pressable>
  );
}

const st = StyleSheet.create({
  back: { width: 44, height: 44, borderRadius: 14, marginLeft: -10, marginBottom: 6, alignItems: 'center', justifyContent: 'center' },
});
