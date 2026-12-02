import { MENU_GROUPS } from '../MoveMenuSheet';

describe('Move menu', () => {
  const routes = MENU_GROUPS.flatMap((g) => g.items.map((i) => i.route));

  it('keeps every screen the header used to open, once', () => {
    expect(routes.sort()).toEqual(['MoveOffers', 'MovePayments', 'MoveRules', 'Profile', 'Support'].sort());
  });

  it('groups money, help and the account', () => {
    expect(MENU_GROUPS.map((g) => g.label)).toEqual(['Money', 'Help', 'You']);
  });
});
