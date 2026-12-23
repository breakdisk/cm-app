/**
 * Signing out. Every button goes through here, so each one ends the sign-in,
 * push token included, and resets the app.
 */
import type { Dispatch } from '@reduxjs/toolkit';
import { logout as clearSession } from './api/auth';
import { logout as signedOut } from '../store/slices/auth';

/** Never waits on the network, so it works offline. */
export async function signOut(dispatch: Dispatch): Promise<void> {
  try {
    await clearSession();
  } catch {
    // Sign out of the app even if the store could not be cleared.
  }
  dispatch(signedOut());
}
