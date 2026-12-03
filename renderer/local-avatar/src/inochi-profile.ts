import type { AvatarState } from "./avatar-state";
import { blinkScaleForHost, blinkWeight, saccadeOffset } from "./idle";
import { meshPose } from "./mesh-profile";

export const INOCHI_PROFILE_ID = "inochi2d@1";
export const MAX_PROFILE_BYTES = 32 * 1024;
const channels = ["headX", "headY", "gazeX", "gazeY", "mouthOpen", "mouthForm",
  "blink", "breath", "joy", "anger", "sadness", "calm", "surprise", "browY", "browAngle"] as const;
type Channel = typeof channels[number];
type Vec2 = [number, number];
export interface Parameter {
  name: string;
  min: Vec2;
  max: Vec2;
  defaults: Vec2;
  is_vec2: boolean;
}
interface Binding {
  parameter: string;
  axis: 0 | 1;
  scale: number;
}
export interface RigProfile {
  bindings: Map<Channel, Binding[]>;
  parameters: Map<string, Parameter>;
  missing: Channel[];
  camera: { x: number; y: number; scale: number };
}
const clamp = (n: number, min: number, max: number) => Math.max(min, Math.min(max, n));
const record = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const finite = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const vec = (v: unknown): v is Vec2 => Array.isArray(v) && v.length === 2 && v.every(finite);

// Exact names only. Never guess that an unrelated parameter controls the mouth.
// A profile can override every default, including disabling a channel with [].
const defaults: Partial<Record<Channel, Binding[]>> = {
  headX: [{ parameter: "Head:: Yaw-Pitch", axis: 0, scale: 1 }],
  headY: [{ parameter: "Head:: Yaw-Pitch", axis: 1, scale: 1 }],
  gazeX: [{ parameter: "Eye:: Direction", axis: 0, scale: 1 }],
  gazeY: [{ parameter: "Eye:: Direction", axis: 1, scale: 1 }],
  mouthOpen: [{ parameter: "Mouth:: Open", axis: 0, scale: 1 }],
  mouthForm: [{ parameter: "Mouth:: Form", axis: 0, scale: 1 }],
  blink: [{ parameter: "Eye:: Left:: Blink", axis: 0, scale: 1 }, { parameter: "Eye:: Right:: Blink", axis: 0, scale: 1 }],
  breath: [{ parameter: "Breathing", axis: 0, scale: 1 }],
};

export function parseRigProfile(descriptors: unknown, raw: unknown = {}): RigProfile {
  if (!Array.isArray(descriptors) || descriptors.length > 512) throw new Error("invalid parameter count");
  const parameters = new Map<string, Parameter>();
  for (const p of descriptors) {
    if (!record(p) || typeof p.name !== "string" || p.name.length === 0 || p.name.length > 256 ||
        !vec(p.min) || !vec(p.max) || !vec(p.defaults) || typeof p.is_vec2 !== "boolean" ||
        parameters.has(p.name)) throw new Error("invalid parameter descriptor");
    for (const a of [0, 1] as const) {
      if (p.min[a] > p.defaults[a] || p.defaults[a] > p.max[a] ||
          Math.abs(p.min[a]) > 1e6 || Math.abs(p.max[a]) > 1e6) throw new Error("invalid parameter range");
    }
    parameters.set(p.name, {name:p.name, min:p.min, max:p.max, defaults:p.defaults, is_vec2:p.is_vec2});
  }
  if (!record(raw) || Object.keys(raw).some(k => !["version", "bindings", "camera"].includes(k)) ||
      (raw.version !== undefined && raw.version !== 1)) throw new Error("invalid profile");
  const overrides = raw.bindings ?? {};
  if (!record(overrides) || Object.keys(overrides).some(k => !channels.includes(k as Channel))) throw new Error("invalid channels");
  const bindings = new Map<Channel, Binding[]>();
  const missing: Channel[] = [];
  for (const channel of channels) {
    const candidates = Object.hasOwn(overrides, channel) ? overrides[channel] : defaults[channel] ?? [];
    if (!Array.isArray(candidates) || candidates.length > 8) throw new Error("invalid binding list");
    const valid: Binding[] = [];
    for (const b of candidates) {
      if (!record(b) || typeof b.parameter !== "string" || b.parameter.length > 256 ||
          (b.axis !== 0 && b.axis !== 1) || !finite(b.scale) || Math.abs(b.scale) > 1) throw new Error("invalid binding");
      const p = parameters.get(b.parameter);
      if (!p || b.scale === 0 || (b.axis === 1 && !p.is_vec2) || p.min[b.axis] === p.max[b.axis]) continue;
      if (valid.some(v => v.parameter === b.parameter && v.axis === b.axis)) throw new Error("duplicate binding");
      valid.push({parameter:b.parameter, axis:b.axis, scale:b.scale});
    }
    if (valid.length === 0) missing.push(channel);
    bindings.set(channel, valid);
  }
  const c = raw.camera ?? {x:0,y:0,scale:0.15};
  if (!record(c) || !finite(c.x) || !finite(c.y) || !finite(c.scale) ||
      Math.abs(c.x) > 10000 || Math.abs(c.y) > 10000 || c.scale < 0.001 || c.scale > 10) throw new Error("invalid camera");
  return {bindings, parameters, missing, camera:{x:c.x,y:c.y,scale:c.scale}};
}

// Start from the rig's neutral defaults each frame. Combine signed normalized
// offsets before converting to the actual axis range, including asymmetric rigs.
export function inochiPose(profile: RigProfile, state: AvatarState, time: number, idle: boolean): Map<string, Vec2> {
  const pose = meshPose(state, time, idle);
  const {expressions, yaw, pitch} = state.current;
  const gesture = state.headPose();
  const gaze = idle ? saccadeOffset(time) : {yaw:0,pitch:0};
  const values: Record<Channel, number> = {
    headX: clamp(yaw / 90 + gesture.y, -1, 1),
    headY: clamp(pitch / 90 - gesture.x, -1, 1),
    gazeX: clamp((yaw + gaze.yaw)/35,-1,1),
    gazeY: clamp((pitch + gaze.pitch)/15,-1,1),
    mouthOpen: pose.mouthOpen!,
    mouthForm: pose.mouthForm!,
    blink: idle ? blinkWeight(time) * blinkScaleForHost([expressions.joy, expressions.calm, expressions.sadness]) : 0,
    breath: idle ? (1-Math.cos(time*Math.PI/2))/2 : 0,
    joy: expressions.joy, anger: expressions.anger, sadness: expressions.sadness,
    calm: expressions.calm, surprise: expressions.surprise,
    browY: pose.browY!, browAngle: pose.browAngle!,
  };
  const offsets = new Map<string, Vec2>();
  for (const [channel, bindings] of profile.bindings) {
    for (const b of bindings) {
      const v = offsets.get(b.parameter) ?? [0,0];
      v[b.axis] += values[channel] * b.scale;
      offsets.set(b.parameter, v);
    }
  }
  const result = new Map<string, Vec2>();
  for (const [name, offset] of offsets) {
    const p = profile.parameters.get(name)!;
    const axis = (a: 0|1) => {
      const v = clamp(offset[a],-1,1);
      const d = p.defaults[a];
      return d + v * (v >= 0 ? p.max[a]-d : d-p.min[a]);
    };
    result.set(name,[axis(0),axis(1)]);
  }
  return result;
}
