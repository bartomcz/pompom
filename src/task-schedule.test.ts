import assert from "node:assert/strict";
import { test } from "node:test";
import { scheduleFromInputs, scheduleLabel } from "./task-schedule.ts";

test("interval form converts hours to minutes and validates bounds", () => {
  assert.deepEqual(scheduleFromInputs("interval", 2, "hours", "", []), {
    kind: "interval",
    minutes: 120,
  });
  for (const value of [0, -1, 525601, NaN, 1.5])
    assert.throws(() =>
      scheduleFromInputs("interval", value, "minutes", "", []),
    );
  assert.equal(
    scheduleLabel({ kind: "interval", minutes: 60 }),
    "Every 1 hour",
  );
  assert.equal(
    scheduleLabel({ kind: "interval", minutes: 5 }),
    "Every 5 minutes",
  );
});

test("daily selects every day; weekday schedules preserve selected days", () => {
  const daily = scheduleFromInputs("daily", 0, "minutes", "09:30", []);
  assert.deepEqual(daily, {
    kind: "calendar",
    time: "09:30",
    days: [1, 2, 3, 4, 5, 6, 7],
  });
  assert.equal(scheduleLabel(daily), "Daily at 09:30");
  const weekly = scheduleFromInputs("weekly", 0, "minutes", "18:00", [5, 1, 3]);
  assert.deepEqual(weekly, {
    kind: "calendar",
    time: "18:00",
    days: [1, 3, 5],
  });
  assert.equal(scheduleLabel(weekly), "Mon, Wed, Fri at 18:00");
  for (const days of [[], [0], [8], [1, 1]])
    assert.throws(() =>
      scheduleFromInputs("weekly", 0, "minutes", "09:00", days),
    );
  assert.throws(() => scheduleFromInputs("daily", 0, "minutes", "24:00", []));
});
