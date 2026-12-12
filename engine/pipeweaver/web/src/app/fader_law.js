// Fader law for mix sends: travel is scaled in dB, with unity (0 dB) at three quarters
// of the travel, like a console fader. The bottom is -90 dB (the daemon treats it as off),
// the top is +12 dB of headroom. Between the points the dB value moves linearly, so the
// range around unity, where sends are usually set, gets most of the travel.

export const MIN_SEND_DB = -90;
export const MAX_SEND_DB = 12;

// [position (0-1), dB]
const POINTS = [
  [0.0, -90],
  [0.15, -60],
  [0.35, -30],
  [0.55, -15],
  [0.75, 0],
  [1.0, 12],
];

function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

/// Fader position (0-1) to dB, rounded to 0.1 dB.
export function positionToDb(position) {
  const p = clamp(position, 0, 1);
  for (let i = 1; i < POINTS.length; i++) {
    const [p1, d1] = POINTS[i];
    if (p <= p1) {
      const [p0, d0] = POINTS[i - 1];
      const db = d0 + (d1 - d0) * (p - p0) / (p1 - p0);
      return Math.round(db * 10) / 10;
    }
  }
  return MAX_SEND_DB;
}

/// dB to fader position (0-1).
export function dbToPosition(db) {
  const d = clamp(db, MIN_SEND_DB, MAX_SEND_DB);
  for (let i = 1; i < POINTS.length; i++) {
    const [p1, d1] = POINTS[i];
    if (d <= d1) {
      const [p0, d0] = POINTS[i - 1];
      return p0 + (p1 - p0) * (d - d0) / (d1 - d0);
    }
  }
  return 1;
}

/// Text for a send level: "-inf" at the bottom, one decimal otherwise.
export function formatDb(db) {
  if (db <= MIN_SEND_DB) {
    return "-inf";
  }
  const sign = db > 0 ? "+" : "";
  return `${sign}${db.toFixed(1)}`;
}
