/**
 * Parcel booking styling for both builds — the same split as authTheme.
 *
 * The default build keeps its original look, value for value: cyan, a green
 * "local" and a purple "international" track. The Move build takes the Move
 * tokens — one cyan accent, the condensed heading face, the tall rounded
 * gradient button — so Parcel, Documents and Balikbayan from the Move home
 * open into a screen that matches the rest of that app.
 */
import type { TextStyle, ViewStyle } from 'react-native';
import { IS_MOVE_APP } from '../../config/variant';
import { HEADING, M } from '../move/theme';

type Grad = [string, string];

export interface BookingTheme {
  canvas: string;
  ink: string;
  accent: string;
  /** The local-delivery track. Green in the default build. */
  local: string;
  /** The international track. Purple in the default build. */
  intl: string;
  /** End stop of the international button gradient. */
  intlDeep: string;
  amber: string;
  danger: string;
  glass: string;
  border: string;
  /** Text and icons on a gradient button. */
  onAccent: string;
  /** rgba() of each colour at an alpha — tints, washes and borders. */
  accentA: (a: number) => string;
  localA: (a: number) => string;
  intlA: (a: number) => string;
  /** Finished steps on the progress bar; null keeps the track colour. */
  stepDone: string | null;
  heading: TextStyle;
  headingSemi: TextStyle;
  mono: TextStyle;
  /** Uppercase section headings and labels. */
  kicker: TextStyle;
  button: ViewStyle;
  buttonText: TextStyle;
  card: ViewStyle;
  /** The back button above the title. */
  back: ViewStyle;
}

const rgba = (rgb: string) => (a: number) => `rgba(${rgb},${a})`;

const CLASSIC: BookingTheme = {
  canvas:      '#050810',
  ink:         '#FFF',
  accent:      '#00E5FF',
  local:       '#00FF88',
  intl:        '#A855F7',
  intlDeep:    '#6B21D8',
  amber:       '#FFAB00',
  danger:      '#FF3B5C',
  glass:       'rgba(255,255,255,0.04)',
  border:      'rgba(255,255,255,0.08)',
  onAccent:    '#050810',
  accentA:     rgba('0,229,255'),
  localA:      rgba('0,255,136'),
  intlA:       rgba('168,85,247'),
  stepDone:    null,
  heading:     { fontFamily: 'SpaceGrotesk-Bold' },
  headingSemi: { fontFamily: 'SpaceGrotesk-SemiBold' },
  mono:        { fontFamily: 'JetBrainsMono-Regular' },
  kicker:      {},
  button:      { borderRadius: 12, paddingVertical: 14 },
  buttonText:  {},
  card:        { borderRadius: 16 },
  back:        {},
};

const accentA = rgba('0,229,255');

const MOVE: BookingTheme = {
  canvas:      M.ground,
  ink:         M.ink,
  accent:      M.accent,
  local:       M.accent,
  intl:        M.accent,
  intlDeep:    M.accentGrad[1],
  amber:       M.amber,
  danger:      M.penalty,
  glass:       M.panel,
  border:      M.hairline,
  onAccent:    M.accentInk,
  accentA,
  localA:      accentA,
  intlA:       accentA,
  stepDone:    'rgba(0,229,255,0.45)',
  heading:     { fontFamily: HEADING, fontWeight: '700' },
  headingSemi: { fontFamily: HEADING, fontWeight: '700' },
  // The Move app sets codes in the system face, as the rest of that app does.
  mono:        {},
  kicker:      { fontFamily: HEADING, letterSpacing: 1.6 },
  button:      { borderRadius: 18, height: 60, paddingVertical: 0 },
  buttonText:  { fontSize: 13, letterSpacing: 1.3, textTransform: 'uppercase' },
  card:        { borderRadius: 20, borderColor: M.hairlineStrong },
  // The Move top bar's back button: bare chevron, 44 pt target.
  back:        { width: 44, height: 44, borderRadius: 14, marginLeft: -10, backgroundColor: 'transparent', borderWidth: 0 },
};

export const B: BookingTheme = IS_MOVE_APP ? MOVE : CLASSIC;

/** The three button gradients, from the theme. */
export const BOOKING_GRAD: { primary: Grad; local: Grad; intl: Grad } = IS_MOVE_APP
  ? { primary: M.accentGrad, local: M.accentGrad, intl: M.accentGrad }
  : { primary: ['#00E5FF', '#A855F7'], local: ['#00FF88', '#00E5FF'], intl: ['#A855F7', '#6B21D8'] };
