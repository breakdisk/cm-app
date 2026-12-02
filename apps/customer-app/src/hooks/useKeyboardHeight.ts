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
 * iOS returns 0: `KeyboardAvoidingView behavior="padding"` already handles it,
 * and lifting twice would float the composer mid-screen.
 */
import { useEffect, useState } from 'react';
import { Dimensions, Keyboard, Platform } from 'react-native';

export function useKeyboardHeight(): number {
  const [height, setHeight] = useState(0);
  useEffect(() => {
    if (Platform.OS !== 'android') return;
    const show = Keyboard.addListener('keyboardDidShow', (e) => {
      const fromTop = Dimensions.get('screen').height - e.endCoordinates.screenY;
      setHeight(Math.max(e.endCoordinates.height, fromTop));
    });
    const hide = Keyboard.addListener('keyboardDidHide', () => setHeight(0));
    return () => { show.remove(); hide.remove(); };
  }, []);
  return height;
}
