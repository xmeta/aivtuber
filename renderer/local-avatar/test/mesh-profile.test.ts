import { expect, test } from "bun:test";
import { AvatarState } from "../src/avatar-state";
import { meshPose } from "../src/mesh-profile";
import { meshModelUrl } from "../src/model-source";

test("the 2D model URL accepts only a loopback archive filename", () => {
  expect(meshModelUrl("my-avatar_2.mavatar", "example")).toBe("/my-avatar_2.mavatar?token=example");
  for (const name of [".mavatar", "../model.mavatar", "https://example.test/model.mavatar", "model.mavatar\n", "x?token=y.mavatar"]) {
    expect(meshModelUrl(name, "example")).toBeNull();
  }
});

test("the 2D face follows the interpolated host pose and resets immediately", () => {
  const state = new AvatarState();
  state.apply({ op: "expression", preset: "surprise", intensity: 1 });
  state.apply({ op: "viseme", viseme: "oh", weight: 0.8 });
  state.apply({ op: "gaze", target: "away" });
  for (let i = 0; i < 5; i++) state.step(0.1);
  const commanded = meshPose(state, 1, false);
  expect(commanded.browY).toBeCloseTo(0.85);
  expect(commanded.mouthOpen).toBeCloseTo(0.6);
  expect(commanded.mouthForm).toBeCloseTo(0.48);
  expect(commanded.gazeX).toBeCloseTo(1);

  state.apply({ op: "gesture", preset: "shake", amplitude: 1 });
  state.step(0.1);
  expect(meshPose(state, 1, false).angleX).toBeGreaterThan(commanded.angleX! + 5);

  state.apply({ op: "reset" });
  expect(meshPose(state, 1, false)).toEqual(meshPose(new AvatarState(), 0, false));
});
