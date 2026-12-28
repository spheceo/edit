import { expect, it } from "vitest";
import { partitionPoint } from "./sorted";

it("finds both ends of a run of equal times, including an empty sequence", () => {
  const times = [0, 0, 1, 3, 3, 3, 4, 6, 7, 7];
  for (let length = 0; length <= times.length; length++) {
    for (let time = -1; time <= 8; time += 0.5) {
      const prefix = times.slice(0, length);
      expect(partitionPoint(length, (i) => times[i] < time)).toBe(prefix.filter((x) => x < time).length);
      expect(partitionPoint(length, (i) => times[i] <= time)).toBe(prefix.filter((x) => x <= time).length);
    }
  }
});
