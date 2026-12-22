//! Google's Mecari as the reader of chibi-tts in place of chibi-yomi (issue #616): the WebAssembly build of Mecari's
//! demo page, run in this process by the wasmi interpreter, with the reading rules of chibi-runtime `mecari/index.mjs`
//! (tag `mecari-v0.1.1`, Apache-2.0) ported to Rust.
//!
//! The build is Emscripten output with embind bindings and no plain C interface, so this is the small part of
//! Emscripten's JavaScript it needs: the registrations of its classes are recorded, the few methods upstream calls are
//! invoked through the function table, and every import that is not implemented here traps. The module gets no file,
//! socket, clock or environment access (its log output is dropped), and its memory is capped. Nothing here reads a file.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use wasmi::{
    Caller, Engine, Extern, ExternType, Func, FuncType, Instance, Linker, Memory, Module, Nullable,
    Ref, Store, StoreLimits, StoreLimitsBuilder, Table, Val, ValType,
};

const MODEL_NAME: &str = "mecari_prons_pitch";
/// The model needs about 130 MiB of the module's memory; a corrupt file cannot grow it past this.
const MAX_MEMORY: usize = 384 * 1024 * 1024;
const PAGE: u64 = 65_536;
/// Memory reserved at once before the model is loaded: growing the interpreter's memory step by step copies it each
/// time and can leave twice as much allocated.
const RESERVED: u64 = 144 * 1024 * 1024;
/// Bounds on what one reading may return, so a wrong pointer cannot make a huge loop or string.
const MAX_ITEMS: i32 = 4_096;
const MAX_STRING: usize = 1 << 16;
const CHUNK: usize = 1 << 20;

/// The reader failed: the module trapped, ran out of its bounds or does not have the expected interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MecariError;

type Result<T> = std::result::Result<T, MecariError>;
type Trap<T> = std::result::Result<T, wasmi::Error>;

fn fail<E>(_: E) -> MecariError {
    MecariError
}

/// One bound function, getter or constructor: a table slot and the context embind passes it first.
#[derive(Debug, Clone, Copy)]
struct Bound {
    invoker: i32,
    context: i32,
}

#[derive(Default)]
struct Registry {
    /// Class or value-object name -> (type id, destructor's table slot).
    types: HashMap<String, (i32, i32)>,
    /// (type id, member) -> method, class function, getter or field getter; "" is the constructor.
    members: HashMap<(i32, String), Bound>,
}

struct Host {
    registry: Registry,
    limits: StoreLimits,
}

fn memory(caller: &mut Caller<'_, Host>) -> Trap<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| wasmi::Error::new("no memory"))
}

fn table(caller: &mut Caller<'_, Host>) -> Trap<Table> {
    caller
        .get_export("__indirect_function_table")
        .and_then(Extern::into_table)
        .ok_or_else(|| wasmi::Error::new("no table"))
}

fn c_string(data: &[u8], at: i32) -> Trap<String> {
    let rest = data
        .get(at as u32 as usize..)
        .ok_or_else(|| wasmi::Error::new("bad name"))?;
    let end = rest.iter().take(256).position(|&b| b == 0).unwrap_or(0);
    Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// The embind and Emscripten imports the build uses; see the module documentation.
fn import(name: &str, mut caller: Caller<'_, Host>, args: &[Val], results: &mut [Val]) -> Trap<()> {
    let int = |i: usize| args.get(i).and_then(Val::i32).unwrap_or(0);
    // C++ exceptions: the build throws none on the paths used, so a throw simply ends the call as a trap.
    if name.starts_with("invoke_") {
        let callee = function(&mut caller, int(0))?;
        return callee.call(&mut caller, &args[1..], results);
    }
    let name_at = |caller: &mut Caller<'_, Host>, at: i32| -> Trap<String> {
        let memory = memory(caller)?;
        c_string(memory.data(&*caller), at)
    };
    let (kind, member, bound): (i32, String, Bound) = match name {
        "_embind_register_class" | "_embind_register_value_object" => {
            let (name_index, destructor) = if name == "_embind_register_class" {
                (10, 12)
            } else {
                (1, 5)
            };
            let type_name = name_at(&mut caller, int(name_index))?;
            let entry = (int(0), int(destructor));
            caller.data_mut().registry.types.insert(type_name, entry);
            return Ok(());
        }
        "_embind_register_class_function" => (
            int(0),
            name_at(&mut caller, int(1))?,
            Bound {
                invoker: int(5),
                context: int(6),
            },
        ),
        "_embind_register_class_class_function" => (
            int(0),
            name_at(&mut caller, int(1))?,
            Bound {
                invoker: int(5),
                context: int(6),
            },
        ),
        "_embind_register_class_property" | "_embind_register_value_object_field" => (
            int(0),
            name_at(&mut caller, int(1))?,
            Bound {
                invoker: int(4),
                context: int(5),
            },
        ),
        "_embind_register_class_constructor" => (
            int(0),
            String::new(),
            Bound {
                invoker: int(4),
                context: int(5),
            },
        ),
        // Only the vectors' `get` uses these, to wrap the element it returns as an `optional`: the element's wire
        // value (a pointer the caller owns) is passed through as the handle.
        "_emval_create_invoker" => {
            set(results, 1);
            return Ok(());
        }
        "_emval_invoke" => {
            let memory = memory(&mut caller)?;
            let mut word = [0_u8; 4];
            memory.read(&caller, int(4) as u32 as usize, &mut word)?;
            set(results, i32::from_le_bytes(word));
            return Ok(());
        }
        "emscripten_resize_heap" => {
            let memory = memory(&mut caller)?;
            let wanted = u64::from(int(0) as u32).div_ceil(PAGE);
            let more = wanted.saturating_sub(memory.size(&caller));
            let grown = memory.grow(&mut caller, more).is_ok();
            set(results, i32::from(grown));
            return Ok(());
        }
        // An empty environment.
        "environ_sizes_get" => {
            let memory = memory(&mut caller)?;
            memory.write(&mut caller, int(0) as u32 as usize, &[0; 4])?;
            memory.write(&mut caller, int(1) as u32 as usize, &[0; 4])?;
            set(results, 0);
            return Ok(());
        }
        "environ_get" => {
            set(results, 0);
            return Ok(());
        }
        // The module logs warnings about some inputs (a number too long to read aloud). The log quotes the text, so
        // it is dropped, and the time the logger asks for is a constant.
        "emscripten_errn" => return Ok(()),
        "clock_time_get" => {
            let memory = memory(&mut caller)?;
            memory.write(&mut caller, int(2) as u32 as usize, &[0; 8])?;
            set(results, 0);
            return Ok(());
        }
        "fd_write" => {
            let memory = memory(&mut caller)?;
            let mut total = 0_u32;
            for i in 0..int(2).clamp(0, 64) {
                let mut length = [0_u8; 4];
                let at = (int(1) as u32).wrapping_add(8 * i as u32 + 4);
                memory.read(&caller, at as usize, &mut length)?;
                total = total.wrapping_add(u32::from_le_bytes(length));
            }
            memory.write(&mut caller, int(3) as u32 as usize, &total.to_le_bytes())?;
            set(results, 0);
            return Ok(());
        }
        _ if name.starts_with("_embind_") => return Ok(()),
        _ => return Err(wasmi::Error::new("unsupported import")),
    };
    caller
        .data_mut()
        .registry
        .members
        .insert((kind, member), bound);
    Ok(())
}

/// The wasm result of an import, as whatever number type the module declares for it.
fn set(results: &mut [Val], value: i32) {
    if let Some(slot) = results.first_mut() {
        *slot = match slot {
            Val::F64(_) => Val::F64(f64::from(value as u32).into()),
            _ => Val::I32(value),
        };
    }
}

fn function(caller: &mut Caller<'_, Host>, slot: i32) -> Trap<Func> {
    let table = table(caller)?;
    match table.get(&mut *caller, u64::from(slot as u32)) {
        Some(Ref::Func(Nullable::Val(func))) => Ok(func),
        _ => Err(wasmi::Error::new("empty table slot")),
    }
}

/// One instance of the module with the model loaded.
struct Live {
    store: Store<Host>,
    instance: Instance,
    memory: Memory,
    table: Table,
    engine: i32,
}

/// What one part of a token says (upstream's `analyze`).
struct Part {
    moras: Vec<String>,
    falls: usize,
    starts: bool,
    pause: bool,
    /// A mark that is not spoken, or one Mecari has no reading for.
    silent: bool,
}

impl Live {
    fn new(engine: &Engine, module: &Module, model: &[u8]) -> Result<Self> {
        let mut linker: Linker<Host> = Linker::new(engine);
        for wanted in module.imports() {
            let ExternType::Func(ty) = wanted.ty() else {
                return Err(MecariError);
            };
            let name = wanted.name().to_owned();
            let results: Vec<ValType> = ty.results().to_vec();
            let ty = FuncType::new(ty.params().iter().copied(), results.iter().copied());
            // An import named twice is defined once.
            let _ = linker.func_new(
                wanted.module(),
                wanted.name(),
                ty,
                move |caller, args, out| {
                    for (slot, kind) in out.iter_mut().zip(&results) {
                        *slot = match kind {
                            ValType::I64 => Val::I64(0),
                            ValType::F32 => Val::F32(0.0_f32.into()),
                            ValType::F64 => Val::F64(0.0_f64.into()),
                            _ => Val::I32(0),
                        };
                    }
                    import(&name, caller, args, out)
                },
            );
        }
        let host = Host {
            registry: Registry::default(),
            limits: StoreLimitsBuilder::new()
                .memory_size(MAX_MEMORY)
                .instances(1)
                .memories(1)
                .tables(1)
                .build(),
        };
        let mut store = Store::new(engine, host);
        store.limiter(|host| &mut host.limits);
        let instance = linker
            .instantiate_and_start(&mut store, module)
            .map_err(fail)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or(MecariError)?;
        let table = instance
            .get_table(&mut store, "__indirect_function_table")
            .ok_or(MecariError)?;
        let mut live = Self {
            store,
            instance,
            memory,
            table,
            engine: 0,
        };
        let more = (RESERVED / PAGE).saturating_sub(memory.size(&live.store));
        memory.grow(&mut live.store, more).map_err(fail)?;
        live.export("__wasm_call_ctors", &[], &mut [])?;

        live.engine = live.construct("MecariWebDemoEngine")?;
        let decompressor = live.construct("StreamingXzDecompressor")?;
        for piece in model.chunks(CHUNK) {
            let buffer = live.alloc(piece.len())?;
            live.write(buffer, piece)?;
            let status = live.method(
                "StreamingXzDecompressor",
                "feedChunkPtr",
                &[decompressor, buffer, piece.len() as i32],
            )?;
            live.free(buffer)?;
            live.check(status)?;
        }
        let name = live.string(MODEL_NAME)?;
        let status = live.method(
            "MecariWebDemoEngine",
            "loadModelFromDecompressor",
            &[live.engine, name, decompressor],
        )?;
        live.check(status)?;
        live.delete("StreamingXzDecompressor", decompressor)?;
        Ok(live)
    }

    fn export(&mut self, name: &str, args: &[Val], results: &mut [Val]) -> Result<()> {
        let func = self
            .instance
            .get_func(&mut self.store, name)
            .ok_or(MecariError)?;
        func.call(&mut self.store, args, results).map_err(fail)
    }

    fn call_slot(&mut self, slot: i32, args: &[i32], returns: bool) -> Result<i32> {
        let Some(Ref::Func(Nullable::Val(func))) =
            self.table.get(&mut self.store, u64::from(slot as u32))
        else {
            return Err(MecariError);
        };
        let args: Vec<Val> = args.iter().map(|&a| Val::I32(a)).collect();
        let mut results = [Val::I32(0)];
        let results = &mut results[..usize::from(returns)];
        func.call(&mut self.store, &args, results).map_err(fail)?;
        Ok(results.first().and_then(Val::i32).unwrap_or(0))
    }

    fn lookup(&self, kind: &str, member: &str) -> Result<Bound> {
        let registry = &self.store.data().registry;
        let (id, _) = *registry.types.get(kind).ok_or(MecariError)?;
        registry
            .members
            .get(&(id, member.to_owned()))
            .copied()
            .ok_or(MecariError)
    }

    /// Call `kind`'s method, getter or class function: `args` follow the context (the object first, if any).
    fn method(&mut self, kind: &str, member: &str, args: &[i32]) -> Result<i32> {
        let bound = self.lookup(kind, member)?;
        let mut all = vec![bound.context];
        all.extend_from_slice(args);
        self.call_slot(bound.invoker, &all, true)
    }

    fn construct(&mut self, kind: &str) -> Result<i32> {
        self.method(kind, "", &[])
    }

    fn delete(&mut self, kind: &str, object: i32) -> Result<()> {
        let (_, destructor) = *self
            .store
            .data()
            .registry
            .types
            .get(kind)
            .ok_or(MecariError)?;
        self.call_slot(destructor, &[object], false).map(drop)
    }

    fn alloc(&mut self, len: usize) -> Result<i32> {
        let mut out = [Val::I32(0)];
        let len = i32::try_from(len).map_err(fail)?;
        self.export("malloc", &[Val::I32(len)], &mut out)?;
        out[0].i32().filter(|&p| p != 0).ok_or(MecariError)
    }

    fn free(&mut self, pointer: i32) -> Result<()> {
        self.export("free", &[Val::I32(pointer)], &mut [])
    }

    fn write(&mut self, pointer: i32, bytes: &[u8]) -> Result<()> {
        self.memory
            .write(&mut self.store, pointer as u32 as usize, bytes)
            .map_err(fail)
    }

    fn bytes(&self, pointer: i32, len: usize) -> Result<&[u8]> {
        let start = pointer as u32 as usize;
        start
            .checked_add(len)
            .and_then(|end| self.memory.data(&self.store).get(start..end))
            .ok_or(MecariError)
    }

    /// An embind `std::string` argument: a length and the bytes. The function it is passed to frees it.
    fn string(&mut self, text: &str) -> Result<i32> {
        let pointer = self.alloc(4 + text.len() + 1)?;
        let mut bytes = (text.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        self.write(pointer, &bytes)?;
        Ok(pointer)
    }

    /// Read and free an embind `std::string` result.
    fn take_string(&mut self, pointer: i32) -> Result<String> {
        let len = u32::from_le_bytes(self.bytes(pointer, 4)?.try_into().map_err(fail)?) as usize;
        if len > MAX_STRING {
            return Err(MecariError);
        }
        let text = std::str::from_utf8(self.bytes(pointer.wrapping_add(4), len)?)
            .map_err(fail)?
            .to_owned();
        self.free(pointer)?;
        Ok(text)
    }

    fn check(&mut self, status: i32) -> Result<()> {
        let ok = self.method("Status", "ok", &[status])?;
        self.delete("Status", status)?;
        if ok & 1 == 1 {
            Ok(())
        } else {
            Err(MecariError)
        }
    }

    fn size(&mut self, vector: &str, object: i32) -> Result<i32> {
        let size = self.method(vector, "size", &[object])?;
        if (0..=MAX_ITEMS).contains(&size) {
            Ok(size)
        } else {
            Err(MecariError)
        }
    }

    fn analyze(&mut self, sentence: &str) -> Result<Vec<Part>> {
        let name = self.string(MODEL_NAME)?;
        let text = self.string(sentence)?;
        let result = self.method("MecariWebDemoEngine", "analyze", &[self.engine, name, text])?;
        if self.method("StatusOrAnalysisResult", "ok", &[result])? & 1 != 1 {
            return Err(MecariError);
        }
        let value = self.method("StatusOrAnalysisResult", "value", &[result])?;
        let tokens = self.method("WebDemoAnalysisResult", "tokens", &[value])?;
        let mut parts = Vec::new();
        for i in 0..self.size("VectorToken", tokens)? {
            let token = self.method("VectorToken", "get", &[tokens, i])?;
            let raw = self.method("WebDemoToken", "pronParts", &[token])?;
            for j in 0..self.size("VectorPronPart", raw)? {
                let part = self.method("VectorPronPart", "get", &[raw, j])?;
                parts.push(self.part(part)?);
                self.delete("WebDemoPronPart", part)?;
                if parts.len() > MAX_ITEMS as usize {
                    return Err(MecariError);
                }
            }
            self.delete("VectorPronPart", raw)?;
            self.delete("WebDemoToken", token)?;
        }
        self.delete("VectorToken", tokens)?;
        self.delete("WebDemoAnalysisResult", value)?;
        self.delete("StatusOrAnalysisResult", result)?;
        Ok(parts)
    }

    fn part(&mut self, part: i32) -> Result<Part> {
        let pointer = self.method("WebDemoPronPart", "pronunciation", &[part])?;
        let pronunciation = self.take_string(pointer)?;
        let has_accent = self.method("WebDemoPronPart", "hasAccent", &[part])? & 1 == 1;
        let accent = self.method("WebDemoPronPart", "accentType", &[part])? & 0xff;
        let starts = self.method("WebDemoPronPart", "phraseStart", &[part])? & 1 == 1;
        // Mecari's special pronunciations: sil-… is a pause, ∅ a mark that is not spoken, * one it has no
        // reading for.
        let argument = self.string(&pronunciation)?;
        let special =
            self.method("MecariWebDemoEngine", "isSpecialPronunciation", &[argument])? & 1 == 1;
        let mut moras = Vec::new();
        if !special {
            let argument = self.string(&pronunciation)?;
            let vector =
                self.method("MecariWebDemoEngine", "splitIntoMorasForRuby", &[argument])?;
            for i in 0..self.size("VectorString", vector)? {
                let mora = self.method("VectorString", "get", &[vector, i])?;
                moras.push(self.take_string(mora)?);
            }
            self.delete("VectorString", vector)?;
        }
        Ok(Part {
            moras,
            falls: if has_accent { accent as usize } else { 0 },
            starts,
            pause: special && pronunciation.starts_with("sil"),
            silent: special && !pronunciation.starts_with("sil"),
        })
    }
}

pub struct Mecari {
    engine: Engine,
    module: Module,
    /// The compressed model, kept to rebuild the instance after a failed reading.
    model: Vec<u8>,
    live: Mutex<Option<Live>>,
}

impl Mecari {
    /// Compile the module and load the model into it. `wasm` and `model` must be the pinned files.
    pub fn load(wasm: &[u8], model: Vec<u8>) -> Result<Self> {
        let engine = Engine::default();
        let module = Module::new(&engine, wasm).map_err(fail)?;
        let live = Live::new(&engine, &module, &model)?;
        Ok(Self {
            engine,
            module,
            model,
            live: Mutex::new(Some(live)),
        })
    }

    /// The reading of a sentence as layer 1 takes it: katakana, `'` where the pitch falls, `/` between accent
    /// phrases and `_` at a pause. Empty if there is nothing to read.
    pub fn reading(&self, sentence: &str) -> Result<String> {
        let mut slot = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        // Taken out for the call: after a trap (or a panic) the instance's memory is not trusted again.
        let mut live = match slot.take() {
            Some(live) => live,
            None => Live::new(&self.engine, &self.module, &self.model)?,
        };
        let parts = live.analyze(sentence)?;
        *slot = Some(live);
        Ok(katakana(&reading(&parts)))
    }
}

/// Whether layer 1 reads a ー after `kana`: as the last vowel before it, or as ん once more after ん.
fn lengthens(kana: &str) -> bool {
    kana.chars().any(|c| !"んンっッー'".contains(c))
        || kana.trim_end_matches(['ー', '\'']).ends_with(['ん', 'ン'])
}

/// Upstream's `reading(tokens)`.
fn reading(parts: &[Part]) -> String {
    struct Phrase {
        kana: String,
        fallen: bool,
        pause: bool,
    }
    let mut phrases: Vec<Phrase> = Vec::new();
    let mut open = false;
    for part in parts {
        if part.pause || part.silent {
            // A pause ends the phrase before it. A mark that is not spoken leaves the phrase as it is.
            if part.pause
                && let Some(last) = phrases.last_mut()
            {
                last.pause = true;
                open = false;
            }
            continue;
        }
        let before = match phrases.last() {
            Some(last) if !part.starts && open => last.kana.clone(),
            _ => String::new(),
        };
        let mut moras: Vec<&str> = Vec::new();
        let mut falls = part.falls;
        for (j, mora) in part.moras.iter().enumerate() {
            if mora != "ー" || lengthens(&format!("{before}{}", moras.concat())) {
                moras.push(mora);
            } else if j < part.falls {
                falls = falls.saturating_sub(1);
            }
        }
        if moras.is_empty() {
            if part.starts {
                open = false;
            }
            continue;
        }
        if part.starts || !open {
            phrases.push(Phrase {
                kana: String::new(),
                fallen: false,
                pause: false,
            });
            open = true;
        }
        let Some(phrase) = phrases.last_mut() else {
            continue;
        };
        // A phrase has one fall; after the first the pitch is already low.
        if falls > 0 && !phrase.fallen {
            let at = falls.min(moras.len());
            phrase.kana.push_str(&moras[..at].concat());
            phrase.kana.push('\'');
            phrase.kana.push_str(&moras[at..].concat());
            phrase.fallen = true;
        } else {
            phrase.kana.push_str(&moras.concat());
        }
    }
    let count = phrases.len();
    phrases
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let after = if i + 1 == count {
                ""
            } else if p.pause {
                "_"
            } else {
                "/"
            };
            p.kana + after
        })
        .collect()
}

/// Mecari writes hiragana; the layer 1 tables are katakana.
fn katakana(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream's short form (`mecari/test/reading.test.mjs`): "と|ー|きょ|ー 3 S" is a part of four moras whose pitch
    /// falls after the third and which starts an accent phrase; "P" is a pause and "X" a mark that is not spoken.
    fn parts(words: &[&str]) -> Vec<Part> {
        words
            .iter()
            .map(|word| {
                let mut fields = word.split(' ');
                let moras = fields.next().unwrap_or_default();
                let mark = moras == "P" || moras == "X";
                Part {
                    pause: moras == "P",
                    silent: moras == "X",
                    moras: if mark {
                        Vec::new()
                    } else {
                        moras.split('|').map(str::to_owned).collect()
                    },
                    falls: fields.next().map_or(0, |f| f.parse().unwrap()),
                    starts: fields.next() == Some("S"),
                }
            })
            .collect()
    }

    #[test]
    fn readings_match_upstream_reading_js() {
        for (words, expected) in [
            (
                &[
                    "と|ー|きょ|ー 3 S",
                    "と",
                    "に",
                    "い|き 0 S",
                    "ま|す 1",
                    "か",
                    "P",
                ][..],
                "とーきょ'ーとに/いきま'すか",
            ),
            (
                &[
                    "は|し 1 S",
                    "お",
                    "も|っ 1 S",
                    "て",
                    "P",
                    "は|し 0 S",
                    "お",
                    "わ|た|る 0 S",
                    "P",
                ],
                "は'しお/も'って_はしお/わたる",
            ),
            (
                &["X", "は|い 1 S", "X", "X", "と", "い|っ 0 S", "た", "P"],
                "は'いと/いった",
            ),
            (&["あ|め 1 S", "が", "ふ|る 1"], "あ'めがふる"),
            (&["は|い 1 S", "P", "そ|ー 1", "で|す"], "は'い_そ'ーです"),
            (
                &["は|い 1 S", "P", "ー|ー 0 S", "P", "い|ー|え 0 S"],
                "は'い_いーえ",
            ),
            (&["ー|あ|め 2 S", "ー", "が"], "あ'めーが"),
            (&["ん|ー 0 S"], "んー"),
            (&["ー|ー 0 S"], ""),
            (&["X", "P"], ""),
        ] {
            assert_eq!(reading(&parts(words)), expected, "{words:?}");
        }
        assert_eq!(katakana("はしお/わたる"), "ハシオ/ワタル");
    }

    #[test]
    fn a_file_that_is_not_the_module_is_refused() {
        assert!(Mecari::load(b"not wasm", Vec::new()).is_err());
    }
}
