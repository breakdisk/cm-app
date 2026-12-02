/**
 * Colours and type for the screens both apps share — Support and Account —
 * split by build, the same way as authTheme.
 *
 * The default build keeps its original values exactly. The Move build takes
 * the Move tokens: one cyan accent (purple and decorative green fold into it),
 * green only where it means "done" or "a person replied", the softer Move red,
 * condensed headings and the system face where the old screens used mono.
 */
import type { TextStyle } from 'react-native';
import { IS_MOVE_APP } from '../../config/variant';
import { HEADING, M } from '../move/theme';

type Grad = [string, string];

export interface ScreenTheme {
  isMove: boolean;
  canvas: string;
  ink: string;
  accent: string;
  /** Plasma purple in the default build. */
  intl: string;
  /** Decorative signal green in the default build. */
  local: string;
  /** Green that carries meaning: verified, a human operator replied. */
  success: string;
  amber: string;
  danger: string;
  glass: string;
  border: string;
  /** Solid background of a bottom sheet. */
  sheet: string;
  accentA: (a: number) => string;
  intlA: (a: number) => string;
  successA: (a: number) => string;
  /** Gradient on the user's chat bubble, the send button and the avatar. */
  grad: Grad;
  /** Colour of a decorative icon: itself by default, the accent in Move. */
  tone: (c: string) => string;
  heading: TextStyle;
  headingSemi: TextStyle;
  mono: TextStyle;
  /** Uppercase section labels. */
  kicker: TextStyle;
}

const rgba = (rgb: string) => (a: number) => `rgba(${rgb},${a})`;

const CLASSIC: ScreenTheme = {
  isMove:      false,
  canvas:      '#050810',
  ink:         '#FFF',
  accent:      '#00E5FF',
  intl:        '#A855F7',
  local:       '#00FF88',
  success:     '#00FF88',
  amber:       '#FFAB00',
  danger:      '#FF3B5C',
  glass:       'rgba(255,255,255,0.04)',
  border:      'rgba(255,255,255,0.08)',
  sheet:       '#0A0E1A',
  accentA:     rgba('0,229,255'),
  intlA:       rgba('168,85,247'),
  successA:    rgba('0,255,136'),
  grad:        ['#00E5FF', '#A855F7'],
  tone:        (c) => c,
  heading:     { fontFamily: 'SpaceGrotesk-Bold' },
  headingSemi: { fontFamily: 'SpaceGrotesk-SemiBold' },
  mono:        { fontFamily: 'JetBrainsMono-Regular' },
  kicker:      {},
};

const accentA = rgba('0,229,255');

const MOVE: ScreenTheme = {
  isMove:      true,
  canvas:      M.ground,
  ink:         M.ink,
  accent:      M.accent,
  intl:        M.accent,
  local:       M.accent,
  success:     M.green,
  amber:       M.amber,
  danger:      M.penalty,
  glass:       M.panel,
  border:      M.hairline,
  // Solid, as the Move menu sheet: a translucent sheet shows the page through.
  sheet:       '#0C1016',
  accentA,
  intlA:       accentA,
  successA:    rgba('0,255,136'),
  grad:        M.accentGrad,
  tone:        () => M.accent,
  heading:     { fontFamily: HEADING, fontWeight: '700' },
  headingSemi: { fontWeight: '600' },
  mono:        {},
  // 11 px: the Move floor for a label at .48 alpha.
  kicker:      { fontFamily: HEADING, fontSize: 11, letterSpacing: 1.6, color: M.label },
};

export const T: ScreenTheme = IS_MOVE_APP ? MOVE : CLASSIC;
