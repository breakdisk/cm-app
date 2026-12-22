/**
 * The agent's summary card: sender, receiver and the shipment, each value or
 * what is still needed, editable in place. Nothing is booked from here.
 */
import React, { useRef } from 'react';
import { Pressable, StyleSheet, Text, TextInput, View, type TextInputProps } from 'react-native';
import {
  editField, isMissing, needsZip,
  type DetailField, type PartyDetails, type ShipmentDetails,
} from './intakeDetails';
import { KIND_LABEL } from './parcelIntent';
import { HEADING, M } from './theme';
import { GhostButton, PrimaryButton, Stepper } from './ui';

type Side = 'sender' | 'receiver';

export function IntakeCard({ details, editing, busy, onChange, onEdit, onConfirm, onRevise, onFieldFocus }: {
  details: ShipmentDetails;
  editing: boolean;
  /** A reading is running: confirming now would leave it out. */
  busy: boolean;
  onChange: (d: ShipmentDetails) => void;
  onEdit: (editing: boolean) => void;
  onConfirm: () => void;
  onRevise: () => void;
  onFieldFocus: (field: TextInput) => void;
}) {
  const miss = (f: DetailField) => isMissing(details, f);
  const abroad = !!details.sender.country && !!details.receiver.country && details.sender.country !== details.receiver.country;
  const showFreight = details.kind === 'balikbayan' || abroad;
  const set = (key: 'weightKg' | 'length' | 'width' | 'height' | 'description', value: string) =>
    onChange({ ...details, [key]: value });

  const party = (side: Side, title: string) => {
    const p = details[side];
    const fromProfile = details.fromProfile.some((f) => f.startsWith(`${side}.`));
    const put = (key: keyof PartyDetails, value: string) => onChange(editField(details, `${side}.${key}`, value));
    const input = (key: keyof PartyDetails, label: string, extra: TextInputProps = {}, flex?: number) => (
      <CardField
        label={label}
        a11y={`${title} ${label.toLowerCase()}`}
        value={p[key]}
        onChangeText={(v) => put(key, v)}
        missing={miss(`${side}.${key}`)}
        onFieldFocus={onFieldFocus}
        style={flex ? { flex } : undefined}
        {...extra}
      />
    );
    const row = (key: keyof PartyDetails, label: string, blank = 'Not given') => (
      <Row
        label={label}
        value={p[key]}
        missing={miss(`${side}.${key}`)}
        blank={blank}
        note={details.fromProfile.includes(`${side}.${key}`) ? 'from your profile' : undefined}
      />
    );
    return (
      <View style={s.section}>
        <Text style={s.sectionTitle} accessibilityRole="header">{title}</Text>
        {editing ? (
          <>
            {fromProfile && <Text style={s.profile}>Some of this is from your profile.</Text>}
            {input('name', 'Name', { autoCapitalize: 'words' })}
            {input('phone', 'Contact number', { keyboardType: 'phone-pad' })}
            {input('address', 'Address')}
            {input('city', 'City', { autoCapitalize: 'words' })}
            <View style={s.pair}>
              {input('zip', 'Zip code', { autoCapitalize: 'characters' }, 1.3)}
              {input('country', 'Country', {
                placeholder: 'PH',
                autoCapitalize: 'characters',
                maxLength: 2,
                onChangeText: (v) => put('country', v.replace(/[^A-Za-z]/g, '').slice(0, 2).toUpperCase()),
                accessibilityHint: 'Two-letter country code, like PH or AE',
              }, 1)}
            </View>
          </>
        ) : (
          <>
            {row('name', 'Name')}
            {row('phone', 'Contact number')}
            {row('address', 'Address')}
            {row('city', 'City')}
            {row('zip', 'Zip code', needsZip(p) ? 'Not given' : 'None used here')}
            {row('country', 'Country')}
          </>
        )}
      </View>
    );
  };

  const size = [details.length, details.width, details.height];

  return (
    <View style={s.card}>
      <View style={s.cardTop}>
        <Text style={s.cardKind}>{KIND_LABEL[details.kind]}</Text>
        <Pressable
          onPress={() => onEdit(!editing)}
          accessibilityRole="button"
          accessibilityLabel={editing ? 'Done editing' : 'Edit these details'}
          style={({ pressed }) => [s.edit, pressed && s.pressed]}
        >
          <Text style={s.editText}>{editing ? 'Done' : 'Edit'}</Text>
        </Pressable>
      </View>

      {party('sender', 'Sender')}
      {party('receiver', 'Receiver')}

      <View style={s.section}>
        <Text style={s.sectionTitle} accessibilityRole="header">Shipping</Text>
        {editing ? (
          <>
            <CardField label="What is being sent" value={details.description} onChangeText={(v) => set('description', v)} onFieldFocus={onFieldFocus} />
            <View style={s.piecesRow}>
              <Text style={s.piecesLabel}>Number of pieces</Text>
              <Stepper value={details.pieces} min={1} max={20} label="pieces" onChange={(n) => onChange({ ...details, pieces: n })} />
            </View>
            <CardField label="Weight (kg)" value={details.weightKg} onChangeText={(v) => set('weightKg', v)} missing={miss('weightKg')} keyboardType="decimal-pad" onFieldFocus={onFieldFocus} />
            <Text style={[s.fieldLabel, miss('dimensions') && s.needed]}>Dimensions (cm){miss('dimensions') ? ' · needed' : ''}</Text>
            <View style={s.pair}>
              {(['length', 'width', 'height'] as const).map((key) => (
                <CardField
                  key={key}
                  bare
                  placeholder={key[0]!.toUpperCase()}
                  a11y={`${key} in centimetres`}
                  value={details[key]}
                  onChangeText={(v) => set(key, v)}
                  keyboardType="decimal-pad"
                  missing={miss('dimensions') && !details[key]}
                  onFieldFocus={onFieldFocus}
                  style={{ flex: 1 }}
                />
              ))}
            </View>
            {showFreight && (
              <View style={[s.pair, { marginTop: 10 }]}>
                {(['sea', 'air'] as const).map((mode) => {
                  const on = (details.freight || 'sea') === mode;
                  return (
                    <Pressable
                      key={mode}
                      onPress={() => onChange({ ...details, freight: mode })}
                      accessibilityRole="button"
                      accessibilityState={{ selected: on }}
                      style={[s.freight, on && s.freightOn]}
                    >
                      <Text style={s.value}>{mode === 'sea' ? 'By sea' : 'By air'}</Text>
                    </Pressable>
                  );
                })}
              </View>
            )}
          </>
        ) : (
          <>
            <Row label="What is being sent" value={details.description} />
            <Row label="Pieces" value={String(details.pieces)} />
            <Row label="Weight" value={details.weightKg ? `${details.weightKg} kg` : ''} missing={miss('weightKg')} />
            <Row label="Dimensions" value={size.every(Boolean) ? `${size.join(' × ')} cm` : ''} missing={miss('dimensions')} />
            {showFreight && <Row label="Freight" value={details.freight === 'air' ? 'By air' : 'By sea'} />}
          </>
        )}
      </View>

      <View style={s.actions}>
        <PrimaryButton label="Yes, this is correct" onPress={onConfirm} disabled={busy} />
        <GhostButton label="Change something" onPress={onRevise} color={M.ink} />
      </View>
    </View>
  );
}

function Row({ label, value, missing, blank = 'Not given', note }: {
  label: string;
  value: string;
  missing?: boolean;
  blank?: string;
  note?: string;
}) {
  const shown = value.trim();
  return (
    <View style={s.row} accessible accessibilityLabel={`${label}: ${missing ? 'needed' : shown || blank}${note ? `, ${note}` : ''}`}>
      <Text style={s.fieldLabelTight}>{label}{note ? ` · ${note}` : ''}</Text>
      <Text style={[s.value, missing ? s.needed : !shown && s.blank]}>{missing ? (shown ? `${shown} · needed` : 'needed') : shown || blank}</Text>
    </View>
  );
}

function CardField({ label, a11y, missing, bare, style, onFieldFocus, ...input }: TextInputProps & {
  label?: string;
  a11y?: string;
  missing?: boolean;
  bare?: boolean;
  style?: any;
  onFieldFocus: (field: TextInput) => void;
}) {
  const ref = useRef<TextInput>(null);
  return (
    <View style={[{ marginTop: bare ? 0 : 10 }, style]}>
      {!bare && <Text style={[s.fieldLabel, missing && s.needed]}>{label}{missing ? ' · needed' : ''}</Text>}
      <TextInput
        ref={ref}
        onFocus={() => { if (ref.current) onFieldFocus(ref.current); }}
        placeholderTextColor={M.faint}
        accessibilityLabel={a11y ?? label}
        style={[s.field, missing && s.fieldMissing]}
        {...input}
      />
    </View>
  );
}

const s = StyleSheet.create({
  card:          { marginTop: 16, borderRadius: 22, padding: 14, backgroundColor: M.panel, borderWidth: 1, borderColor: M.hairlineStrong },
  cardTop:       { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 10 },
  cardKind:      { flex: 1, fontFamily: HEADING, fontWeight: '700', fontSize: 20, color: M.ink },
  edit:          { minHeight: 44, minWidth: 64, paddingHorizontal: 14, borderRadius: 12, alignItems: 'center', justifyContent: 'center', borderWidth: 1, borderColor: M.accentBorder, backgroundColor: M.accentTint },
  editText:      { fontSize: 14, color: M.accent },
  pressed:       { transform: [{ scale: 0.96 }] },
  section:       { marginTop: 12, paddingTop: 12, borderTopWidth: 1, borderTopColor: M.hairline },
  sectionTitle:  { fontFamily: HEADING, fontSize: 11, letterSpacing: 1.6, textTransform: 'uppercase', color: M.label },
  profile:       { fontSize: 12, lineHeight: 17, color: M.muted, marginTop: 6 },
  row:           { marginTop: 8 },
  fieldLabelTight: { fontSize: 11, color: M.faint },
  value:         { fontSize: 15, lineHeight: 21, color: M.ink },
  blank:         { color: M.faint },
  needed:        { color: M.amberText },
  pair:          { flexDirection: 'row', gap: 8 },
  fieldLabel:    { fontSize: 11, color: M.faint, marginBottom: 5, marginTop: 10 },
  field:         { minHeight: 46, borderRadius: 12, paddingHorizontal: 12, paddingVertical: 9, fontSize: 15, color: M.ink, backgroundColor: 'rgba(255,255,255,0.05)', borderWidth: 1, borderColor: M.hairlineStrong },
  fieldMissing:  { borderColor: M.amberBorder, backgroundColor: M.amberTint },
  piecesRow:     { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', gap: 8, marginTop: 10 },
  piecesLabel:   { fontSize: 14, color: M.ink },
  freight:       { flex: 1, minHeight: 44, borderRadius: 12, alignItems: 'center', justifyContent: 'center', borderWidth: 1, borderColor: M.hairlineStrong },
  freightOn:     { borderColor: M.accent, backgroundColor: M.accentTintStrong },
  actions:       { marginTop: 16, gap: 10 },
});
