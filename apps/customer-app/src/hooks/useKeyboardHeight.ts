/**
 * Height of the on-screen keyboard on Android, 0 when it is closed.
 *
 * Expo SDK 54 draws Android apps edge-to-edge, so the window no longer
 * shrinks when the keyboard opens (`adjustResize` has no effect) and
 * `KeyboardAvoidingView` with no behaviour does nothing. Anything pinned to
 * the bottom of the screen, like the Move composer, stays under the keyboard
 * unless it is lifted by this height.
 *
 * Measured from the keyboard's top edge to the bottom of the screen, not
 * from `endCoordinates.height`: that height leaves out the navigation bar,
 * which edge-to-edge also draws under, so the composer sat a bar too low.
 *
 * The first opening after launch: React Native looks for the keyboard only
 * when the view tree lays out again (ReactRootView's onGlobalLayout), and
 * edge-to-edge, nothing lays out when the keyboard opens — so the first
 * `keyboardDidShow` never came and the field stayed under the keys until the
 * second try. While a field is focused and no show has arrived, the returned
 * height flips between 0 and 1 px a few times; that 1 px of layout makes
 * React Native look, see the keyboard and send the event.
 *
 * iOS returns 0: `KeyboardAvoidingView behavior="padding"` already handles it,
 * and lifting twice would float the composer mid-screen.
 */
import { useEffect, useState } from 'react';
import { Dimensions, Keyboard, Platform, TextInput } from 'react-native';

/** How often to look for a focused field, and how many nudges per focus. */
const NUDGE_EVERY_MS = 250;
const NUDGES_PER_FOCUS = 8;

export function useKeyboardHeight(): number {
  const [height, setHeight] = useState(0);
  const [nudge, setNudge] = useState(0);
  useEffect(() => {
    if (Platform.OS !== 'android') return;
    let shown = false;
    let lastFocused: unknown = null;
    let nudges = 0;
    const show = Keyboard.addListener('keyboardDidShow', (e) => {
      shown = true;
      const fromTop = Dimensions.get('screen').height - e.endCoordinates.screenY;
      setNudge(0);
      setHeight(Math.max(e.endCoordinates.height, fromTop));
    });
    const hide = Keyboard.addListener('keyboardDidHide', () => {
      shown = false;
      setHeight(0);
    });
    const timer = setInterval(() => {
      const focused = TextInput.State.currentlyFocusedInput();
      if (focused !== lastFocused) { lastFocused = focused; nudges = 0; }
      if (!focused || shown || nudges >= NUDGES_PER_FOCUS) return;
      nudges += 1;
      setNudge((n) => (n ? 0 : 1));
    }, NUDGE_EVERY_MS);
    return () => { show.remove(); hide.remove(); clearInterval(timer); };
  }, []);
  return height || nudge;
}

/** True when the keyboard is up — not the 1 px nudge above. */
export function keyboardOpen(height: number): boolean {
  return height > 1;
}
