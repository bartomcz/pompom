export type Schedule =
  | { kind: "interval"; minutes: number }
  | { kind: "calendar"; time: string; days: number[] };

const weekdays = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

export function scheduleFromInputs(
  kind: string,
  interval: number,
  unit: string,
  time: string,
  days: number[],
): Schedule {
  if (kind === "interval") {
    const minutes = interval * (unit === "hours" ? 60 : 1);
    if (!Number.isSafeInteger(minutes) || minutes < 1 || minutes > 525600)
      throw new Error("Choose an interval from 1 to 525600 whole minutes.");
    return { kind, minutes };
  }
  if (
    !["daily", "weekly"].includes(kind) ||
    !/^([01]\d|2[0-3]):[0-5]\d$/.test(time)
  )
    throw new Error("Choose a valid local time.");
  const selected =
    kind === "daily" ? [1, 2, 3, 4, 5, 6, 7] : [...days].sort((a, b) => a - b);
  if (
    !selected.length ||
    selected.some((day) => !Number.isInteger(day) || day < 1 || day > 7) ||
    new Set(selected).size !== selected.length
  )
    throw new Error("Choose at least one weekday.");
  return { kind: "calendar", time, days: selected };
}

export function scheduleLabel(schedule: Schedule): string {
  if (schedule.kind === "interval") {
    const hours = schedule.minutes % 60 === 0;
    const amount = hours ? schedule.minutes / 60 : schedule.minutes;
    return `Every ${amount} ${hours ? "hour" : "minute"}${amount === 1 ? "" : "s"}`;
  }
  const days =
    schedule.days.length === 7
      ? "Daily"
      : [...schedule.days]
          .sort((a, b) => a - b)
          .map((day) => weekdays[day - 1])
          .join(", ");
  return `${days} at ${schedule.time}`;
}
