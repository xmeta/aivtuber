import { expect, test } from "bun:test";
import { AvatarState } from "../src/avatar-state";
import { inochiPose, parseRigProfile, type Parameter } from "../src/inochi-profile";
import { inochiModelUrl } from "../src/inochi";

const descriptors: Parameter[] = [
  {name:"Head:: Yaw-Pitch",min:[-2,-1],max:[3,1],defaults:[0,0],is_vec2:true},
  {name:"Mouth",min:[0,-2],max:[2,2],defaults:[2,0],is_vec2:true},
  {name:"Brow",min:[-1,0],max:[1,1],defaults:[0,0],is_vec2:false},
];
const profile = {
  version:1,
  bindings:{
    mouthOpen:[{parameter:"Mouth",axis:0,scale:-1}],
    mouthForm:[{parameter:"Mouth",axis:1,scale:1}],
    joy:[{parameter:"Brow",axis:0,scale:1}],
  },
};

test("model and sidecar are same-origin, authenticated single filenames", () => {
  expect(inochiModelUrl("Aka.inx","a&b")).toBe("/Aka.inx?token=a%26b");
  expect(inochiModelUrl("Aka.inp","a",true)).toBe("/Aka.inp.json?token=a");
  for (const name of [".inp","../a.inx","a/b.inx","a.inx\n","a%2f.inx","a.inx?token=x","https://x/a.inp","a.INP","a".repeat(125)+".inp"]) {
    expect(inochiModelUrl(name,"token")).toBeNull();
  }
});

test("vector axes, asymmetric ranges, five distinct vowels, reset and gaze", () => {
  const rig = parseRigProfile(descriptors,profile);
  const state = new AvatarState();
  expect(inochiPose(rig,state,0,false).get("Mouth")).toEqual([2,0]);
  const outputs = new Set<string>();
  for (const viseme of ["aa","ih","ou","ee","oh"] as const) {
    state.snapToNeutral();
    state.apply({op:"viseme",viseme,weight:1});
    for (let i=0;i<10;i++) state.step(0.1);
    const mouth = inochiPose(rig,state,0,false).get("Mouth")!;
    expect(mouth[0]).toBeLessThan(2);
    expect(mouth[0]).toBeGreaterThanOrEqual(0);
    expect(Math.abs(mouth[1])).toBeLessThanOrEqual(2);
    outputs.add(mouth.join(","));
  }
  expect(outputs.size).toBe(5);
  state.apply({op:"expression",preset:"joy",intensity:1});
  state.apply({op:"gaze",target:"away"});
  for (let i=0;i<10;i++) state.step(0.1);
  expect(inochiPose(rig,state,0,false).get("Brow")![0]).toBeCloseTo(1);
  expect(inochiPose(rig,state,0,false).get("Head:: Yaw-Pitch")![0]).toBeCloseTo(35/90*3);
  state.apply({op:"reset"});
  expect(inochiPose(rig,state,0,false)).toEqual(inochiPose(rig,new AvatarState(),0,false));
});

test("missing bindings leave neutral values untouched and malformed profiles fail", () => {
  const rig = parseRigProfile(descriptors,{bindings:{mouthOpen:[{parameter:"missing",axis:0,scale:1}],joy:[{parameter:"Brow",axis:1,scale:1}]}});
  expect(rig.missing).toContain("mouthOpen");
  expect(rig.missing).toContain("joy");
  expect(inochiPose(rig,new AvatarState(),0,false).has("Mouth")).toBeFalse();
  expect(() => parseRigProfile(descriptors,{version:2})).toThrow();
  expect(() => parseRigProfile(descriptors,{bindings:{mouthOpen:[{parameter:"Mouth",axis:0,scale:2}]}})).toThrow();
  expect(() => parseRigProfile(descriptors,{camera:{x:0,y:0,scale:Infinity}})).toThrow();
  expect(() => parseRigProfile([...descriptors,descriptors[0]])).toThrow();
  expect(() => parseRigProfile([{...descriptors[0],defaults:[99,0]}])).toThrow();
});
