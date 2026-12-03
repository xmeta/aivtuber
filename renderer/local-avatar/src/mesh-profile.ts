import type { AvatarState } from "./avatar-state";
import { blinkScaleForHost, blinkWeight, saccadeOffset } from "./idle";
import type { MouthViseme } from "./profile";

export const MESH_PROFILE_ID = "mesh-avatar@1";

// The Mesh Avatar runtime's kana shapes (open, form) blended by aivtuber's
// existing viseme weights. The runtime's kana player handles its own clock,
// while these weights already carry the scheduled timing and transitions.
const VOWELS: Readonly<Record<MouthViseme, readonly [number, number]>> = {
  aa: [0.9, 0], ih: [0.5, -0.85], ou: [0.4, 0.9], ee: [0.62, -0.4], oh: [0.75, 0.6],
};
const clamp = (value: number, min: number, max: number): number => Math.min(max, Math.max(min, value));

export function meshPose(state: AvatarState, time: number, idle: boolean): Record<string, number> {
  const { expressions, visemes, yaw, pitch } = state.current;
  const { joy, anger, sadness, calm, surprise } = expressions;
  let mouthOpen = 0;
  let mouthForm = 0;
  for (const viseme of Object.keys(VOWELS) as MouthViseme[]) {
    const [open, form] = VOWELS[viseme];
    mouthOpen += visemes[viseme] * open;
    mouthForm += visemes[viseme] * form;
  }
  const blink = idle ? blinkWeight(time) * blinkScaleForHost([joy, calm, sadness]) : 0;
  const gaze = idle ? saccadeOffset(time) : { yaw: 0, pitch: 0 };
  const eyeOpen = clamp((1 - 0.26 * joy - 0.25 * anger - 0.2 * sadness - 0.18 * calm + 0.2 * surprise) * (1 - blink), 0, 1.25);
  const gesture = state.headPose();
  const degrees = 180 / Math.PI;
  const eyeSmile = clamp(0.7 * joy + 0.3 * calm, 0, 1);
  return {
    angleX: clamp(yaw * 0.24 + gesture.y * degrees, -30, 30),
    angleY: clamp(pitch * 0.18 - gesture.x * degrees, -30, 30),
    gazeX: clamp((yaw + gaze.yaw) / 35, -1, 1),
    gazeY: clamp((pitch + gaze.pitch) / 15, -1, 1),
    eyeLOpen: eyeOpen,
    eyeROpen: eyeOpen,
    eyeSmile,
    eyeLSmile: eyeSmile,
    browY: clamp(0.25 * joy - 0.55 * anger - 0.22 * sadness + 0.85 * surprise, -1, 1),
    browAngle: clamp(0.85 * anger - 0.75 * sadness, -1, 1),
    blush: clamp(0.35 * joy + 0.1 * calm, 0, 1),
    mouthOpen: clamp(mouthOpen, 0, 1),
    mouthForm: clamp(mouthForm, -1, 1),
  };
}
