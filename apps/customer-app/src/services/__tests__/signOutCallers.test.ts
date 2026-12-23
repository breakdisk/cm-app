/**
 * A button that clears the session itself leaves the push token behind, and the
 * phone keeps getting that customer's notifications. Only `signOut` may do it.
 */
import * as fs from 'fs';
import * as path from 'path';

const SRC = path.resolve(__dirname, '../..');

function sources(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap(entry => {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) return entry.name === '__tests__' ? [] : sources(full);
    return /\.tsx?$/.test(entry.name) ? [full] : [];
  });
}

function filesMatching(pattern: RegExp): string[] {
  return sources(SRC)
    .filter(file => pattern.test(fs.readFileSync(file, 'utf8')))
    .map(file => path.relative(SRC, file).replace(/\\/g, '/'));
}

it('only signOut imports the session logout', () => {
  expect(filesMatching(/import\s*\{[^}]*\blogout\b[^}]*\}\s*from\s*['"][^'"]*\/auth['"]/))
    .toEqual(['services/signOut.ts']);
});

it('no screen resets the signed-in state itself', () => {
  expect(filesMatching(/authActions\.logout/)).toEqual([]);
});
