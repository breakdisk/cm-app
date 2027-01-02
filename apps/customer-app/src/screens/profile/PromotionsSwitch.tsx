/** "Promotions & offers": the server's answer, off and disabled until it is known. */
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Pressable, Switch, Text, View, type TextStyle, type ViewStyle } from 'react-native';
import { getMyConsent, setMyConsent } from '../../services/api/consent';
import { T } from '../shared/screenTheme';

export function PromotionsSwitch({ navigation, styles }: {
  navigation?: any;
  /** The row styles of the other switches on the screen. */
  styles: { toggleRow: ViewStyle; toggleLabel: TextStyle; toggleSub: TextStyle };
}) {
  const [granted, setGranted] = useState<boolean | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<'load' | 'save' | null>(null);
  const busy = useRef(false);

  const load = useCallback(() => {
    // A save under way has the newer answer.
    if (busy.current) return;
    setError(null);
    getMyConsent()
      .then((value) => { if (!busy.current) setGranted(value); })
      .catch(() => { if (!busy.current) { setGranted(null); setError('load'); } });
  }, []);

  useEffect(() => {
    load();
    return navigation?.addListener?.('focus', load);
  }, [navigation, load]);

  function change(value: boolean) {
    const before = granted;
    busy.current = true;
    setSaving(true);
    setError(null);
    setGranted(value);
    setMyConsent(value)
      .catch(() => { setGranted(before); setError('save'); })
      .finally(() => { busy.current = false; setSaving(false); });
  }

  const on = granted === true;
  return (
    <View style={[styles.toggleRow, { gap: 12 }]}>
      <View style={{ flex: 1 }}>
        <Text style={styles.toggleLabel}>Promotions & offers</Text>
        <Text style={styles.toggleSub}>
          Send me offers and news by app notification, WhatsApp, SMS and email. You can stop any time.
        </Text>
        {!!error && (
          <Text style={[styles.toggleSub, { color: T.danger }]} accessibilityLiveRegion="polite">
            {error === 'load' ? "We couldn't load this setting." : "We couldn't save this. Please try again."}
          </Text>
        )}
        {error === 'load' && (
          <Pressable onPress={load} accessibilityRole="button" style={{ minHeight: 44, justifyContent: 'center' }}>
            <Text style={[styles.toggleLabel, { color: T.accent }]}>Try again</Text>
          </Pressable>
        )}
      </View>
      <Switch
        accessibilityLabel="Promotions & offers"
        value={on}
        disabled={granted === null || saving}
        onValueChange={change}
        trackColor={{ false: T.border, true: T.accent + '60' }}
        thumbColor={on ? T.accent : 'rgba(255,255,255,0.3)'}
      />
    </View>
  );
}
