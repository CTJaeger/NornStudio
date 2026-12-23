/**
 * Fixtures for the turn-fidelity helpers (plan .agent-plan-turn-fidelity.md,
 * 2026-12-13): the blended live strip estimate and the no-tool-use flag.
 * Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { calibrationTokens, noToolsFlag, turnEstimate } from './turn-fidelity.ts';

test('turnEstimate falls through to the raw value without a calibrated base', () => {
	// Fresh conversation (no baseline): chars/4 is the only basis there is —
	// the streamed value shows unchanged, exactly as before the blend.
	assert.equal(turnEstimate(null, null, 63703, 12345), 63703);
	assert.equal(turnEstimate(undefined, 500, 63703, 12345), 63703);
	// No stream event yet and no base: the fallback estimate.
	assert.equal(turnEstimate(null, null, undefined, 12345), 12345);
});

test('turnEstimate shows the calibrated base before the first stream event', () => {
	// The strip never opens on the uncalibrated spike: from the turn's start
	// the base shows, even once the backend starts reporting.
	assert.equal(turnEstimate(35000, null, undefined, 12345), 35000);
});

test('turnEstimate adds the backend growth on top of the calibrated base', () => {
	// Dense content: the backend's first event (est0) over-counted the real
	// payload, so later events below it clamp — the strip sits on the base
	// and never jumps UP mid-turn either.
	assert.equal(turnEstimate(35000, 65000, 65000, 0), 35000);
	assert.equal(turnEstimate(35000, 65000, 60000, 0), 35000);
	// Growth above the first event rides on top, 1:1.
	assert.equal(turnEstimate(35000, 65000, 70000, 0), 40000);
	// Monotone in the streamed value: more tool results never lower the strip.
	const base = turnEstimate(35000, 65000, 66000, 0);
	const more = turnEstimate(35000, 65000, 76000, 0);
	assert.ok(more > base, 'strip must be monotone in the streamed estimate');
});

test('turnEstimate never dips below the calibrated base at turn end', () => {
	// The incident (2026-12-13): mid-turn showed ~65k (uncalibrated chars/4),
	// post-turn snapped to ~35k (calibrated) — read as lost content. The
	// blend's floor IS the calibrated base, so the end-of-turn value can
	// only approach it, never fall under it.
	const mid = turnEstimate(35000, 65000, 70000, 0);
	const postTurnBase = 35454; // re-anchored by the turn's real input_tokens
	assert.ok(mid >= postTurnBase, 'mid-turn must not sit below the post-turn base');
	assert.equal(turnEstimate(35454, null, undefined, 0), 35454);
});

test('noToolsFlag marks only zero-round turns that reported work with tools available', () => {
	assert.equal(noToolsFlag(0, true, 0, true), true);
	// A plain reply (the guard did not hold): never flagged.
	assert.equal(noToolsFlag(0, true, 0, false), false);
	assert.equal(noToolsFlag(0, true, 0, undefined), false);
	// Tools ran: never flagged.
	assert.equal(noToolsFlag(3, true, 2, true), false);
	// No tool surface this turn (workspace closed, tools off): the model
	// could not act — not a fabrication.
	assert.equal(noToolsFlag(0, false, 0, true), false);
	assert.equal(noToolsFlag(0, null, 0, true), false);
	// Cross-check guard: the backend says 0 rounds but the event stream saw
	// tool activity — trust neither, leave the answer clean.
	assert.equal(noToolsFlag(0, true, 2, true), false);
	// Unknown payload (older backend): no flag rather than a wrong one.
	assert.equal(noToolsFlag(undefined, true, 0, true), false);
});

test('calibrationTokens anchors on the first round, not on the tool traffic', () => {
	// A tool-heavy turn: 60k went out in round 1, the last round carried 150k.
	// The stored history costs what round 1 cost.
	assert.equal(calibrationTokens(60000, 150000), 60000);
	// A turn without tools: both are the same round.
	assert.equal(calibrationTokens(42000, 42000), 42000);
	// No anchored event seen: the reported usage stands, as before.
	assert.equal(calibrationTokens(null, 42000), 42000);
	assert.equal(calibrationTokens(undefined, 42000), 42000);
	// The server reported less at the end (truncated prompt): never above it.
	assert.equal(calibrationTokens(60000, 30000), 30000);
	// No usage at all: no calibration.
	assert.equal(calibrationTokens(60000, null), null);
	assert.equal(calibrationTokens(null, undefined), null);
});
