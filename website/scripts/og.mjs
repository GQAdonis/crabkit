// Renders public/og.png (1200x630) from an SVG built here. Run: node scripts/og.mjs
// Needs Bricolage as system fonts (CKBrico Bold/Text instances); otherwise it falls back.
import sharp from 'sharp';
import { readFileSync } from 'node:fs';

const mark = readFileSync(new URL('../src/assets/mark.svg', import.meta.url), 'utf8')
  .replace(/<svg[^>]*>/, '').replace('</svg>', '').replaceAll('#E4572E', '#FF6B47');

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630">
  <rect width="1200" height="630" fill="#0F1A26"/>
  <g transform="translate(96 92) scale(2.6) translate(-12 -9)">${mark}</g>
  <text x="96" y="330" font-family="CKBrico Bold, Bricolage Grotesque, sans-serif" font-size="88" fill="#E6ECF2" letter-spacing="-3">Swap the binary.</text>
  <text x="96" y="430" font-family="CKBrico Bold, Bricolage Grotesque, sans-serif" font-size="88" fill="#E6ECF2" letter-spacing="-3">Keep everything else.</text>
  <text x="96" y="530" font-family="CKBrico Text, Bricolage Grotesque, sans-serif" font-size="34" fill="#9AA8B8">crabkit, a LiveKit-compatible SFU rewritten in Rust</text>
</svg>`;

await sharp(Buffer.from(svg)).png().toFile(new URL('../public/og.png', import.meta.url).pathname);
console.log('wrote public/og.png');
