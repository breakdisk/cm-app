# Driver app — Load-to-completion flow on the mobile design

Branch `feat/driver-app/new-design-load-flow` (off `master` `de1dd342`).
App: `apps/driver-app-android` (Kotlin, Compose). UI-only: no backend contract change.

## Which design

There is one driver design on disk, in two copies of the same handoff:

| Folder | Driver file | Status |
| --- | --- | --- |
| `Uber Freight mobile app design/design_handoff_mobile_apps/` | `Driver App v2.dc.html` (12 Sep) | superseded |
| `Uber Freight mobile app design part2/design_handoff_promotions_penalty_home/` | `Driver App v2.dc.html` (14 Sep) — base + decline/drop/release + grace clock | **this one** |
| `e2e/Uber Freight mobile app design/` | byte-identical copy of part2 | — |

The consumer "Move" app (`Consumer App v2.dc.html`) is a separate file and is out of scope.

**Most of this design is already in the app.** Commits `d450bc56` (Move flavor),
`e7e56b9b` (restyle on `:core:designsystem`), `4960f1d6` (grace clock + leave sheet)
and `eab6d546` (HOS clock) built it in September behind the `move` flavor
(`BuildConfig.MOVE_UI`). The palette question the handoff says to settle first is
already settled: `MoveTheme.NightColors` uses CLAUDE.md's `#00E5FF` / `#FFAB00` /
`#00FF88` on `#050810`, with sun mode. This plan is the **remaining delta**, not a rebuild.

## The design's flow

`board` → `gig` (offer detail) → claim → `circuit` (route) → swipe to start →
`active` (stop) ⇄ `map` (navigate) → swipe when unloaded → `pin` (PIN or 3-frame photo)
→ swipe to close the stop → `wallet` ("BACK TO THE BOARD").
`decline` is one sheet with three modes: offer (pre-accept), drop (post-accept), release (grace expired).

## Screen map

| Design screen | Code today | State | Work |
| --- | --- | --- | --- |
| Shell: header + sun toggle, dock (Loads/Route/Stack/Compliance/Wallet), primary CTA above the dock | `MoveBottomBar`, `MoveScreenHeader`, `MoveSunToggle` | built | none |
| **Swipe-to-confirm bar** (76 dp track, 60 dp knob, commits past 72 %) | — | **missing** | new `MoveSwipeToConfirm` in `:core:designsystem`, with a TalkBack/double-tap action so it is never swipe-only |
| **Digit reel** (animated amounts) | — | **missing** | new `MoveDigitReel`; used on board earnings, offer rate, wallet balance |
| `board` Loads | `move/LoadsBoardScreen.kt` `Board` | built | reel on earnings; stop cards → open the stop (not just navigate) |
| `gig` Offer detail | `LoadsBoardScreen.kt` `OfferDetail` | built | after a win: "CLAIMED — REVIEW THE ROUTE" → Route tab (today the screen just closes) |
| `decline` · offer mode | `OfferDetail` pass button (one tap) | **changed** | confirm step with the real consequence (acceptance before → after, from `offers_seen`/`offers_claimed`). **No reason chips**: `POST /v1/offers/:id/pass` takes no body, so "used to tune the board" would be false |
| `decline` · drop / release | `feature/delivery/LeaveScreen.kt` | built | none |
| 1:1 assignment (FCM `task_assigned`) | `feature/assignment/AssignmentScreen.kt` | **not restyled** | restyle to the offer-detail layout; keep accept/reject + `RejectReasonSheet` (reject *does* take a reason) |
| `circuit` Route | `feature/route/RouteScreen.kt` | built | add "SWIPE TO START THE ROUTE" → next pending stop |
| `map` Navigate | `feature/navigation/NavigationScreen.kt` | **not restyled** | design chrome around the existing Mapbox view: turn card, ETA / distance / drive tiles, header, primary "I'VE ARRIVED" (geofenced arrival stays server-decided) |
| `active` Stop | `feature/delivery/ArrivalScreen.kt` | built | primary action becomes "SWIPE WHEN UNLOADED" / "SWIPE WHEN LOADED" (pickup) |
| Pickup stop (POP) | `feature/pickup/PickupScreen.kt` | **not restyled** | restyle on Move tokens (design has no separate pickup screen — reuse the stop + proof patterns); swipe to confirm custody |
| `pin` Proof | `feature/pod/PodScreen.kt` | built | PIN / PHOTO tabs to the design; "SWIPE TO CLOSE THE STOP" replaces the submit button, armed only when the proof is complete |
| `wallet` Completion | `PodScreen` `SubmittedPane` → Home | **changed** | Move build lands on the Wallet tab after a closed stop, with "BACK TO THE BOARD" |

Out of the Load→completion flow, left as they are: hub scan, stack/AR, compliance,
chat, call, voice, home-move survey.

## Rules kept

- `device_timestamp` is still captured where it is today — scan callback, shutter,
  confirm tap — never at swipe-release-to-network time. The swipe's commit **is**
  the confirmation tap, so its timestamp is read at commit, exactly where the button's was.
- POD geofence (200 m, server) and POP track metadata (A/B/C) untouched; only the
  composables around `PickupViewModel` / `PodViewModel` change.
- Restyles apply to every flavor (as `e7e56b9b` did). **Navigation changes**
  (route → stop swipe, completion → wallet) are gated on `BuildConfig.MOVE_UI`, so
  `dev`/`staging`/`prod` keep today's flow.
- Every colour from `LocalMoveColors` — no literals, or sun mode breaks.
- Driver controls 56–64 dp; layouts checked at 360 × 640 dp and with 1.3× font scale.

## Order

1. `:core:designsystem` — `MoveSwipeToConfirm`, `MoveDigitReel` (+ unit tests for the commit threshold).
2. Board, offer detail, decline confirm, assignment.
3. Route swipe, navigation restyle.
4. Stop swipe, pickup restyle, POD tabs + swipe.
5. Completion → wallet.
6. Build `assembleMoveDebug` + both unit-test variants; emulator screenshots at phone sizes.
