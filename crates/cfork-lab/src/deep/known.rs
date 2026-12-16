//! What the types that every program has give back, as far as code goes on with it: `unwrap` of an
//! `Option`, `map` of a list. Not more than that, as nobody's work adds to them.

use crate::deep::code::Kind;
use std::collections::HashSet;
use std::sync::OnceLock;

/// What comes of a method or a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gives(pub &'static str);

/// Each line has types, their methods, and what comes of them: `=` is the type itself, `0` the
/// first thing in its `<…>`, `fn` what the given function returns, and `given` what is given.
const RUST: &str = "
Option Result|unwrap expect unwrap_or unwrap_or_default unwrap_or_else unwrap_unchecked get_or_insert get_or_insert_with insert|0
Option Result|as_ref as_mut as_deref as_deref_mut take cloned copied filter or or_else xor replace inspect inspect_err|=
Option|map|Option<fn>
Option|zip|Option<(0,?)>
Option Result|and_then map_or map_or_else|fn
Option|ok_or ok_or_else|Result<0>
Option Result|context with_context|Result<0>
Option|transpose|?
Option Result|is_some is_none is_ok is_err is_some_and is_ok_and is_none_or|bool
Option Result|iter iter_mut into_iter|Iter<0>
Result|ok|Option<0>
Result|err|Option<1>
Result|unwrap_err expect_err|1
Result|map|Result<fn,1>
Result|map_err|Result<0,fn>
[]|iter iter_mut into_iter drain into_par_iter par_iter|Iter<0>
[]|first last first_mut last_mut get get_mut pop pop_front pop_back front back front_mut back_mut peek peek_mut iter_max|Option<0>
[]|remove swap_remove|0
[]|replace|Option<0>
[]|as_slice as_mut_slice to_vec into_vec clone as_ref as_mut to_owned into_boxed_slice split_off as_mut_ptr as_ptr into_sorted_vec borrow borrow_mut leak|=
[]|chunks windows chunks_exact split chunks_mut rchunks chunk_by|Iter<=>
[]|split_at split_at_mut|(=,=)
[]|split_first split_last split_first_mut split_last_mut|Option<(0,=)>
[]|len capacity partition_point|int
[]|is_empty contains starts_with ends_with contains_key|bool
[]|join concat|?
[]|union intersection difference symmetric_difference range|Iter<0>
[]|binary_search binary_search_by binary_search_by_key|Result<int,int>
Iter|next last nth min max min_by max_by min_by_key max_by_key next_back find reduce peek next_if next_if_eq peek_mut|Option<0>
Iter|filter skip take rev skip_while take_while step_by chain inspect peekable fuse cycle by_ref cloned copied into_iter iter sorted sorted_by sorted_by_key dedup unique|=
Iter|map|Iter<fn>
Iter|filter_map flat_map map_while flatten|Iter<fn.0>
Iter|find_map|fn
Iter|enumerate|Iter<(int,0)>
Iter|zip|Iter<(0,given.0)>
Iter|any all eq ne lt|bool
Iter|count len rposition|int
Iter|position|Option<int>
Iter|fold|?
Iter|collect|[]<0>
Map|get get_mut remove insert|Option<1>
Map|entry|Entry<0,1>
Map|keys into_keys|Iter<0>
Map|values values_mut into_values|Iter<1>
Map|iter iter_mut into_iter drain range range_mut|Iter<(0,1)>
Map|get_key_value first_key_value last_key_value pop_first pop_last remove_entry first last|Option<(0,1)>
Map|clone to_owned as_ref as_mut|=
Map|len|int
Map|is_empty contains_key|bool
Entry|or_default or_insert or_insert_with or_insert_with_key into_mut get get_mut insert|1
Entry|and_modify|=
Entry|key|0
Mutex RwLock|lock write read into_inner get_mut try_lock|Result<0>
RefCell|borrow borrow_mut into_inner get_mut replace take|0
RefCell|try_borrow try_borrow_mut|Result<0>
Cell|get take replace into_inner|0
OnceCell OnceLock|get_or_init|0
OnceCell OnceLock|get get_mut into_inner take|Option<0>
Weak|upgrade|Option<0>
Sender Receiver Channel|recv try_recv recv_timeout blocking_recv|Result<0>
Receiver|iter try_iter into_iter|Iter<0>
JoinHandle|join|Result<0>
str|to_string to_owned into_boxed_str trim trim_start trim_end trim_matches trim_start_matches trim_end_matches to_lowercase to_uppercase replace replacen repeat clone as_str as_ref into_string to_ascii_lowercase to_ascii_uppercase as_mut_str borrow into_owned deref|=
str|lines split split_whitespace splitn rsplit rsplitn split_terminator split_inclusive matches split_ascii_whitespace|Iter<str>
str|chars|Iter<char>
str|bytes|Iter<int>
str|char_indices|Iter<(int,char)>
str|match_indices|Iter<(int,str)>
str|split_once rsplit_once|Option<(str,str)>
str|split_at|(str,str)
str|strip_prefix strip_suffix get|Option<str>
str|find rfind|Option<int>
str|len capacity|int
str|is_empty starts_with ends_with contains eq_ignore_ascii_case is_char_boundary|bool
str|as_bytes into_bytes to_vec|[]<int>
str|parse|Result<?>
int|clone min max abs pow wrapping_add wrapping_sub wrapping_mul saturating_add saturating_sub saturating_mul rem_euclid signum to_be to_le clamp count_ones leading_zeros trailing_zeros is_multiple_of div_ceil rotate_left rotate_right swap_bytes|=
int|checked_add checked_sub checked_mul checked_div checked_pow|Option<int>
int|to_string|str
bool|then then_some|Option<fn>
char|to_ascii_lowercase to_ascii_uppercase clone|=
char|to_string|str
char|len_utf8|int
char|to_digit|Option<int>
char bool int|is_alphanumeric is_whitespace is_ascii_digit is_alphabetic is_uppercase is_lowercase is_ascii_alphabetic|bool
Path|join|=
Path|parent|Option<=>
Path|ancestors|Iter<=>
Path|display|Display
Path|to_string_lossy|str
Path|exists is_file is_dir is_absolute starts_with ends_with|bool
Path|to_path_buf with_extension with_file_name as_path to_owned clone|=
Range|rev into_iter clone step_by|Iter<int>
Range|map|Iter<fn>
Range|filter_map flat_map|Iter<fn.0>
Range|filter skip take|Iter<int>
Range|find next|Option<int>
Range|contains any all|bool
Range|enumerate|Iter<(int,int)>
Display|to_string|str
Future|await|0
";

const JS: &str = "
[]|map|[]<fn>
[]|flatMap|[]<fn.0>
[]|filter slice concat reverse sort splice fill toSorted toReversed toSpliced copyWithin with values|=
[]|flat|[]<0.0>
[]|find at pop shift findLast|0
[]|join toString|str
[]|entries|[]<(int,0)>
[]|keys|[]<int>
[]|includes some every has delete|bool
[]|indexOf findIndex lastIndexOf findLastIndex push unshift|int
[]|add|=
Map WeakMap|get|1
Map WeakMap|set|=
Map WeakMap|has delete|bool
Map|keys|[]<0>
Map|values|[]<1>
Map|entries|[]<(0,1)>
Promise|then|Promise<fn.then>
Promise|catch finally|=
str|trim trimStart trimEnd toLowerCase toUpperCase slice substring substr replace replaceAll padStart padEnd repeat charAt concat at normalize toString toFixed toLocaleString toISOString toLocaleDateString|str
str|split|[]<str>
str|match|[]<str>
str|matchAll|[]<?>
str|includes startsWith endsWith|bool
str|indexOf lastIndexOf charCodeAt codePointAt search localeCompare|int
int|toFixed toString toLocaleString toPrecision|str
Date|toISOString toString toLocaleString toLocaleDateString toLocaleTimeString toDateString toJSON|str
Date|getTime getFullYear getMonth getDate getHours getMinutes getSeconds getDay valueOf getTimezoneOffset|int
pattern|test|bool
pattern|exec|[]<str>
";

const PYTHON: &str = "
[]|pop popleft|0
[]|copy union intersection difference symmetric_difference|=
[]|index count|int
[]|issubset issuperset isdisjoint|bool
[]|__enter__|=
[]|__next__|0
dict|get pop setdefault|1
dict|items|[]<(0,1)>
dict|keys|[]<0>
dict|values|[]<1>
dict|popitem|(0,1)
dict|copy|=
str|strip lstrip rstrip lower upper title capitalize casefold swapcase replace format format_map join center ljust rjust zfill expandtabs translate removeprefix removesuffix decode encode hex|=
str|split rsplit splitlines|[]<str>
str|partition rpartition|(str,str,str)
str|startswith endswith isdigit isalpha isalnum isspace isupper islower isidentifier isnumeric isdecimal istitle|bool
str|find rfind index rindex count|int
Path|resolve absolute expanduser joinpath with_suffix with_name with_stem relative_to rename replace readlink __enter__ samefile|=
Path|read_text as_posix as_uri|str
Path|read_bytes|str
Path|iterdir glob rglob|[]<=>
Path|exists is_file is_dir is_absolute is_symlink match|bool
file|read readline getvalue|str
file|readlines|[]<str>
file|__enter__|=
int|bit_length|int
datetime|replace astimezone|=
datetime|isoformat strftime|str
Thread Lock RLock Popen Pool Executor ThreadPoolExecutor|__enter__|=
";

/// Functions, and methods of types themselves.
const RUST_MADE: &str = "
Some|Option<given>
Ok|Result<given>
Err|Result<?,given>
Box.new Rc.new Arc.new Cow.Owned Cow.Borrowed Rc.clone Arc.clone Pin.new Box.pin Reverse Saturating Wrapping ManuallyDrop.new|given
Mutex.new|Mutex<given>
RwLock.new|RwLock<given>
RefCell.new|RefCell<given>
Cell.new|Cell<given>
OnceCell.new OnceLock.new|OnceCell<?>
Rc.downgrade Arc.downgrade|Weak<given>
str.new str.from str.with_capacity str.from_utf8_lossy str.from_iter|str
str.from_utf8|Result<str>
Path.new Path.from|Path
Vec.from Vec.from_iter []|[]<given.0>
from_str from_slice from_reader from_value|Result<0>
drop|?
";

const JS_MADE: &str = "
Object.keys|[]<str>
Object.values|[]<given.0>
Object.entries|[]<(str,given.0)>
Object.freeze Object.seal Object.assign structuredClone|given
Array.from Array.of|[]<given.0>
Array.isArray Number.isInteger Number.isNaN Number.isFinite isNaN isFinite Boolean|bool
JSON.stringify String String.fromCharCode encodeURIComponent decodeURIComponent String.raw btoa atob|str
Number parseInt parseFloat Number.parseInt Number.parseFloat Date.now Math.max Math.min Math.round Math.floor Math.ceil Math.abs Math.random Math.sqrt Math.pow Math.trunc Math.sign Math.hypot Math.log performance.now setTimeout setInterval requestAnimationFrame|int
Promise.resolve|Promise<given>
Symbol|Symbol
useState|(state,?)
$state|state
useRef|Ref<state>
useMemo|fn
useCallback useDeferredValue $derived|given
useReducer|(fn,?)
createContext|Context<state>
useContext|given.0
ref shallowRef|VueRef<state>
computed|VueRef<fn>
expect|-
";

const PYTHON_MADE: &str = "
str repr chr input hex bin oct format ascii bytes bytearray|str
int len abs round hash ord id sum float divmod pow complex|int
bool isinstance issubclass callable hasattr any all|bool
sorted list set frozenset tuple reversed iter deque filter Counter|[]<given.0>
enumerate|[]<(int,given.0)>
range|[]<int>
next min max|given.0
dict defaultdict OrderedDict vars globals locals|dict<?,?>
open|file
type|given.type
Path.cwd Path.home|Path
datetime.now datetime.utcnow datetime.fromtimestamp datetime.strptime datetime.fromisoformat|datetime
StringIO BytesIO NamedTemporaryFile TemporaryFile|file
copy deepcopy|given
cast|given.type.value
";

const GO_MADE: &str = "
append|given
";

/// One name for all that work alike.
pub fn plain(kind: Kind, name: &str) -> &str {
    match kind {
        Kind::Rust => match name {
            "String" | "str" | "OsString" | "OsStr" => "str",
            "Path" | "PathBuf" => "Path",
            "Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "IndexSet" | "BinaryHeap"
            | "SmallVec" | "ArrayVec" | "LinkedList" | "[]" => "[]",
            "HashMap" | "BTreeMap" | "IndexMap" | "FxHashMap" | "AHashMap" | "DashMap" => "Map",
            "Iterator"
            | "IntoIterator"
            | "DoubleEndedIterator"
            | "ExactSizeIterator"
            | "Iter"
            | "IterMut"
            | "IntoIter"
            | "Peekable"
            | "Enumerate"
            | "Rev"
            | "Drain" => "Iter",
            "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64"
            | "i128" | "isize" | "f32" | "f64" | "int" | "float" => "int",
            _ => name,
        },
        Kind::Js => match name {
            "Array" | "ReadonlyArray" | "Set" | "ReadonlySet" | "WeakSet" | "Iterable"
            | "IterableIterator" | "Iterator" | "Generator" | "ArrayLike" | "NodeList"
            | "NodeListOf" | "HTMLCollection" | "AsyncIterable" | "AsyncGenerator"
            | "MapIterator" | "SetIterator" | "ArrayIterator" | "[]" => "[]",
            "Map" | "ReadonlyMap" => "Map",
            "Promise" | "PromiseLike" | "Thenable" => "Promise",
            "string" | "str" | "String" => "str",
            "number" | "bigint" | "int" | "float" | "Number" => "int",
            "boolean" | "bool" | "Boolean" => "bool",
            "RegExp" | "pattern" => "pattern",
            _ => name,
        },
        Kind::Python => match name {
            "list" | "List" | "Sequence" | "Iterable" | "Iterator" | "set" | "Set"
            | "frozenset" | "FrozenSet" | "AbstractSet" | "deque" | "Deque" | "Collection"
            | "Generator" | "MutableSequence" | "MutableSet" | "AsyncIterator"
            | "AsyncIterable" | "AsyncGenerator" | "Reversible" | "KeysView" | "ValuesView"
            | "[]" => "[]",
            "dict" | "Dict" | "Mapping" | "MutableMapping" | "defaultdict" | "DefaultDict"
            | "OrderedDict" => "dict",
            "str" | "bytes" | "bytearray" | "Text" | "AnyStr" | "LiteralString" => "str",
            "int" | "float" | "complex" => "int",
            "tuple" | "Tuple" => "tuple",
            "Awaitable" | "Coroutine" | "Future" | "Task" | "Promise" => "Promise",
            "Path" | "PurePath" | "PosixPath" => "Path",
            "TextIO" | "IO" | "BinaryIO" | "StringIO" | "BytesIO" | "TextIOWrapper" | "file" => {
                "file"
            }
            "datetime" | "date" => "datetime",
            _ => name,
        },
        Kind::Go => match name {
            "str" => "string",
            "float" => "int",
            _ => name,
        },
    }
}

/// Types that let one at what is in them as if it were there by itself.
pub fn is_around(kind: Kind, name: &str) -> bool {
    match kind {
        Kind::Rust => matches!(
            name,
            "Box"
                | "Rc"
                | "Arc"
                | "Cow"
                | "Pin"
                | "Ref"
                | "RefMut"
                | "MutexGuard"
                | "RwLockReadGuard"
                | "RwLockWriteGuard"
                | "ManuallyDrop"
                | "LazyLock"
                | "LazyCell"
                | "Lazy"
                | "NonNull"
                | "PhantomData"
        ),
        _ => false,
    }
}

/// Whether a name is there without an import.
pub fn is_there(kind: Kind, name: &str) -> bool {
    let all = match kind {
        Kind::Rust => {
            "Vec String str Option Result Box Some None Ok Err Iterator IntoIterator Clone Copy \
             Debug Default Drop Eq Ord PartialEq PartialOrd Hash Send Sync Sized Fn FnMut FnOnce \
             From Into TryFrom TryInto AsRef AsMut ToString ToOwned DoubleEndedIterator \
             ExactSizeIterator Extend Unpin char bool u8 u16 u32 u64 u128 usize i8 i16 i32 i64 \
             i128 isize f32 f64 [] int float pattern Range Future drop Display Ordering \
             FromIterator"
        }
        Kind::Js => {
            "string number boolean bigint symbol void null undefined Array ReadonlyArray Map Set \
             WeakMap WeakSet WeakRef Promise PromiseLike Date RegExp Error TypeError RangeError \
             SyntaxError AggregateError Function Object String Number Boolean Symbol BigInt Math \
             JSON Intl Reflect Proxy console document window globalThis global process navigator \
             location history localStorage sessionStorage performance crypto fetch URL \
             URLSearchParams Headers Request Response FormData Blob File FileReader AbortController \
             AbortSignal Event CustomEvent EventTarget MessageEvent WebSocket Worker Node Element \
             HTMLElement Document Window NodeList NodeListOf HTMLCollection DOMRect MutationObserver \
             ResizeObserver IntersectionObserver Uint8Array Uint16Array Uint32Array Int8Array \
             Int16Array Int32Array Float32Array Float64Array Uint8ClampedArray ArrayBuffer \
             SharedArrayBuffer DataView Buffer TextEncoder TextDecoder Iterable Iterator \
             IterableIterator AsyncIterable AsyncGenerator Generator ArrayLike setTimeout \
             clearTimeout setInterval clearInterval queueMicrotask requestAnimationFrame \
             cancelAnimationFrame structuredClone parseInt parseFloat isNaN isFinite \
             encodeURIComponent decodeURIComponent encodeURI decodeURI require alert atob btoa \
             ReadableStream WritableStream TransformStream EventSource XMLHttpRequest Image Audio \
             AudioContext CanvasRenderingContext2D SVGElement KeyboardEvent MouseEvent PointerEvent \
             TouchEvent DragEvent InputEvent FocusEvent WheelEvent ClipboardEvent Storage DOMParser \
             Selection Text Comment DocumentFragment ShadowRoot CSSStyleDeclaration Notification \
             Response Atomics WebAssembly [] str int float bool pattern ReadonlyMap ReadonlySet \
             Record Deno Bun $state $derived import"
        }
        Kind::Python => {
            "str int float bool bytes bytearray list dict set frozenset tuple object type complex \
             range len print open repr sorted reversed enumerate zip map filter iter next min max \
             sum any all abs round hash id ord chr isinstance issubclass callable getattr setattr \
             hasattr delattr vars dir super input format memoryview slice property staticmethod \
             classmethod globals locals divmod pow hex bin oct ascii exec eval compile None \
             BaseException Exception ValueError TypeError KeyError IndexError AttributeError \
             OSError IOError RuntimeError NotImplementedError StopIteration KeyboardInterrupt \
             ImportError ModuleNotFoundError FileNotFoundError PermissionError UnicodeDecodeError \
             UnicodeError LookupError ArithmeticError ZeroDivisionError AssertionError SystemExit \
             TimeoutError ConnectionError EOFError NameError MemoryError RecursionError \
             FileExistsError UnicodeEncodeError SyntaxError OverflowError Warning UserWarning \
             DeprecationWarning BlockingIOError BrokenPipeError InterruptedError [] file"
        }
        Kind::Go => {
            "string bool byte rune error int int8 int16 int32 int64 uint uint8 uint16 uint32 uint64 \
             uintptr float32 float64 complex64 complex128 len cap make new append copy delete panic \
             recover print println close min max clear map [] chan comparable str float"
        }
    };
    // Asked for nearly every name of a file.
    static ALL: [OnceLock<HashSet<&str>>; 4] = [const { OnceLock::new() }; 4];
    let all = ALL[kind as usize].get_or_init(|| all.split_whitespace().collect());
    all.contains(name)
        || kind == Kind::Js
            && name.starts_with("HTML")
            && (name.ends_with("Element") || name.ends_with("ElementTagNameMap"))
}

/// Whether a type is one of those that every program has, by the name that `plain` gives it.
pub fn is_known(kind: Kind, name: &str) -> bool {
    is_there(kind, name) || plain(kind, name) != name
}

/// Whether a type has others in it, whose names are not always written.
pub fn has_more(name: &str) -> bool {
    matches!(
        name,
        "[]" | "Map"
            | "Option"
            | "Result"
            | "Iter"
            | "Entry"
            | "Mutex"
            | "RwLock"
            | "RefCell"
            | "Cell"
            | "OnceCell"
            | "OnceLock"
            | "Weak"
            | "Sender"
            | "Receiver"
            | "Promise"
            | "dict"
            | "tuple"
            | "Poll"
            | "WeakMap"
            | "Record"
            | "Future"
            | "Ref"
            | "Context"
            | "VueRef"
            | "chan"
            | "map"
            | "WeakRef"
            | "Generator"
    )
}

/// Whether a module that comes with the language only gives things of its own, and never what it
/// got before. `from` is empty for what is there without an import.
pub fn gives_own(kind: Kind, from: &str, name: &str) -> bool {
    let all = match (kind, from) {
        (Kind::Js, "") => {
            return name.starts_with("HTML")
                || is_one_of(
                    "document navigator console location history localStorage sessionStorage \
                     performance crypto fetch URL URLSearchParams Headers Request Response \
                     FormData Blob File FileReader AbortController AbortSignal Event KeyboardEvent \
                     MouseEvent PointerEvent TouchEvent DragEvent InputEvent FocusEvent WheelEvent \
                     ClipboardEvent MessageEvent WebSocket Element HTMLElement Node Document Date \
                     RegExp Error TypeError RangeError Math Intl DOMRect ResizeObserver \
                     MutationObserver IntersectionObserver Image Audio AudioContext \
                     CanvasRenderingContext2D SVGElement EventSource XMLHttpRequest TextEncoder \
                     TextDecoder ArrayBuffer DataView Buffer Uint8Array Float32Array Uint32Array \
                     Storage DOMParser Selection Notification ReadableStream WritableStream import",
                    name,
                );
        }
        // Its types, not what one gives to its functions.
        (Kind::Js, "react" | "react-dom") => return name.starts_with(char::is_uppercase),
        (Kind::Js, from) => {
            return is_one_of(
                "fs fs/promises path os crypto child_process url http https net zlib buffer tty \
                 readline querystring perf_hooks",
                from.trim_start_matches("node:"),
            );
        }
        (Kind::Python, "") => return name.ends_with("Error") || name.ends_with("Exception"),
        (Kind::Python, _) => {
            "os re json time datetime pathlib subprocess shutil tempfile logging math hashlib \
             base64 socket struct string urllib http argparse csv sqlite3 uuid zipfile tarfile io \
             glob platform signal stat ssl shlex textwrap traceback binascii codecs configparser \
             email gzip zlib bz2 lzma select getpass locale errno decimal fractions calendar html \
             mimetypes secrets fnmatch difflib"
        }
        _ => return false,
    };
    is_one_of(all, from.split('.').next().unwrap_or(from))
}

fn is_one_of(all: &str, name: &str) -> bool {
    all.split_whitespace().any(|w| w == name)
}

fn table(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Rust => (RUST, RUST_MADE),
        Kind::Js => (JS, JS_MADE),
        Kind::Python => (PYTHON, PYTHON_MADE),
        Kind::Go => ("", GO_MADE),
    }
}

/// What a method of such a type gives.
pub fn method(kind: Kind, of: &str, name: &str) -> Option<Gives> {
    let has = |list: &str, one: &str| list.split(' ').any(|w| w == one);
    table(kind).0.lines().find_map(|line| {
        let mut parts = line.split('|');
        let (types, names, gives) = (parts.next()?, parts.next()?, parts.next()?);
        (has(types, of) && has(names, name)).then_some(Gives(gives))
    })
}

/// What a function gives, or a method of the type itself: `Some`, `Object.keys`.
pub fn made(kind: Kind, name: &str) -> Option<Gives> {
    table(kind).1.lines().find_map(|line| {
        let (names, gives) = line.split_once('|')?;
        names.split(' ').any(|w| w == name).then_some(Gives(gives))
    })
}

/// What a function gets that is given to a method: the place in the `<…>` of the type.
pub fn handed(kind: Kind, of: &str, method: &str, nth: usize) -> Option<&'static str> {
    let item = |all: &[&str]| all.contains(&method) && nth == 0;
    Some(match (kind, of) {
        (Kind::Rust, "Iter" | "[]" | "Range") => {
            let item_first = [
                "map",
                "filter",
                "for_each",
                "any",
                "all",
                "find",
                "position",
                "flat_map",
                "filter_map",
                "inspect",
                "take_while",
                "skip_while",
                "map_while",
                "find_map",
                "max_by_key",
                "min_by_key",
                "partition",
                "retain",
                "retain_mut",
                "sort_by_key",
                "sort_unstable_by_key",
                "rposition",
                "sorted_by_key",
                "sort_by_cached_key",
                "dedup_by_key",
                "binary_search_by",
                "binary_search_by_key",
                "partition_point",
                "next_if",
                "iter_mut",
                "try_for_each",
                "sum_by",
            ];
            let both = [
                "sort_by",
                "sort_unstable_by",
                "max_by",
                "min_by",
                "reduce",
                "dedup_by",
                "sorted_by",
                "is_sorted_by",
                "chunk_by",
            ];
            if of == "Range" && (item(&item_first) || both.contains(&method)) {
                "int"
            } else if item(&item_first)
                || both.contains(&method) && nth < 2
                || matches!(method, "fold" | "try_fold" | "scan") && nth == 1
            {
                "0"
            } else {
                return None;
            }
        }
        (Kind::Rust, "Option") if nth == 0 => match method {
            "map" | "and_then" | "is_some_and" | "filter" | "inspect" | "map_or"
            | "map_or_else" | "is_none_or" => "0",
            _ => return None,
        },
        (Kind::Rust, "Result") if nth == 0 => match method {
            "map" | "and_then" | "is_ok_and" | "inspect" | "map_or" => "0",
            "map_err" | "unwrap_or_else" | "or_else" | "inspect_err" | "is_err_and" => "1",
            _ => return None,
        },
        (Kind::Rust, "Map") if method == "retain" => ["0", "1"].get(nth)?,
        (Kind::Rust, "Entry") if method == "and_modify" => "1",
        (Kind::Js, "[]") => {
            let item_first = [
                "map",
                "filter",
                "forEach",
                "find",
                "some",
                "every",
                "flatMap",
                "findIndex",
                "findLast",
                "findLastIndex",
            ];
            if item(&item_first)
                || matches!(method, "sort" | "toSorted") && nth < 2
                || matches!(method, "reduce" | "reduceRight") && nth == 1
            {
                "0"
            } else if item_first.contains(&method) && nth == 1 {
                "int"
            } else {
                return None;
            }
        }
        (Kind::Js, "Map") if method == "forEach" => ["1", "0"].get(nth)?,
        (Kind::Js, "Promise") if method == "then" && nth == 0 => "0",
        (Kind::Go, "[]") if method == "range" => ["int", "0"].get(nth)?,
        (Kind::Go, "map") if method == "range" => ["0", "1"].get(nth)?,
        (Kind::Go, "chan") if method == "range" && nth == 0 => "0",
        (Kind::Go, "string") if method == "range" => "int",
        _ => return None,
    })
}
