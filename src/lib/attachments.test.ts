/**
 * Fixtures for the attachment helpers (ROADMAP 1g): mime sniffing, the
 * vision-table mirror, and the base64 plumbing. Run with `npm test`
 * (node --test, native TS stripping — no test framework dep). The canvas
 * downscale is DOM-bound and exercised by the live smoke test, not here.
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import {
	base64ToBytes,
	bytesToBase64,
	mimeFromName,
	modelSupportsVision,
	textToBase64,
	visionSupported
} from './attachments.ts';

test('mime sniffing covers images, pdf and text, refuses the rest', () => {
	assert.equal(mimeFromName('shot.png'), 'image/png');
	assert.equal(mimeFromName('photo.JPG'), 'image/jpeg');
	assert.equal(mimeFromName('doc.pdf'), 'application/pdf');
	assert.equal(mimeFromName('notes.txt'), 'text/plain');
	assert.equal(mimeFromName('main.rs'), 'text/plain');
	assert.equal(mimeFromName('data.json'), 'application/json');
	// SVG is scriptable and no wire shape takes it: not in the map.
	assert.equal(mimeFromName('logo.svg'), null);
	assert.equal(mimeFromName('archive.zip'), null);
	assert.equal(mimeFromName('noextension'), null);
});

test('the vision mirror matches the Rust table', () => {
	// Cloud families: always vision.
	assert.equal(modelSupportsVision('anthropic', 'claude-sonnet-5-5'), true);
	assert.equal(modelSupportsVision('gemini', 'gemini-2.5-flash'), true);
	// OpenAI-compatible: known vision ids.
	assert.equal(modelSupportsVision('openai_compat', 'gpt-4o-mini'), true);
	assert.equal(modelSupportsVision('openai_compat', 'o3-mini'), true);
	assert.equal(modelSupportsVision('openai_compat', 'qwen4-35b-a3b'), true);
	assert.equal(modelSupportsVision('openai_compat', 'Qwen2.5-VL-7B'), true);
	assert.equal(modelSupportsVision('openai_compat', 'llava-v1.6'), true);
	// Text-only and unknown read as "no" (the safe direction).
	assert.equal(modelSupportsVision('openai_compat', 'llama3.1'), false);
	assert.equal(modelSupportsVision('openai_compat', 'gpt-3.5-turbo'), false);
	assert.equal(modelSupportsVision('openai_compat', ''), false);
});

test('the override beats the table in both directions', () => {
	// Unknown id, forced on.
	assert.equal(visionSupported('openai_compat', 'mystery', true), true);
	// A family the table allows, forced off.
	assert.equal(visionSupported('anthropic', 'claude-sonnet-5-5', false), false);
	// No override: the table decides.
	assert.equal(visionSupported('openai_compat', 'llama3.1', null), false);
	assert.equal(visionSupported('openai_compat', 'gpt-4o', undefined), true);
});

test('base64 round-trips bytes and text', () => {
	const bytes = new Uint8Array([0, 1, 254, 255, 128, 64]);
	const b64 = bytesToBase64(bytes);
	assert.deepEqual(base64ToBytes(b64), bytes);
	// A payload larger than one String.fromCharCode chunk still round-trips.
	const big = new Uint8Array(0x8000 + 17);
	for (let i = 0; i < big.length; i++) big[i] = i % 256;
	assert.deepEqual(base64ToBytes(bytesToBase64(big)), big);
	// Text attachments encode as UTF-8 base64.
	assert.equal(base64ToBytes(textToBase64('hi')).length, 2);
	assert.equal(atob(textToBase64('hi')), 'hi');
});