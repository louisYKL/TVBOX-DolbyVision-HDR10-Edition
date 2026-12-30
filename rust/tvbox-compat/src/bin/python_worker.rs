//! Standalone CPython child runner for Android, not an app-process interpreter.
//!
//! Build this file directly with rustc (no Cargo dependency or manifest changes).
//! Package the PIE executable as `lib/<abi>/libtvbox_python_worker.so`, together
//! with the SDK's other `lib*.so` files, and require APK native-library extraction.
//! NEVER copy the executable or extension DSOs into filesDir and execute/load them.
//!
//! PythonUdsPool supplies exactly `-I -S -B <worker.py> <socket> <nonce>`, clears
//! the environment and changes cwd. Thus all native libraries are located beside
//! this executable; Python home is `<worker.py's grandparent>/python-sdk`, with a
//! `python311.zip` made from the official SDK's bytecode, stored without compression
//! so encodings can import before the zlib extension finder has been installed.
//! A desktop-layout fallback is `<native-library-directory>/../../home`.
//!
//! APK extraction requires lib*.so names, whereas CPython normally expects
//! _socket.cpython-311.so, etc. The provisioner preserves the extension ELF bytes
//! under `libtvbox_py_<module>.so`; a child-only finder uses ExtensionFileLoader
//! with the ORIGINAL module name, preserving each extension's PyInit symbol.
//!
//! The pinned 3.11 runtime still supports Py_SetPythonHome/Py_SetPath. Py_BytesMain
//! constructs and parses CPython's own PyConfig, so no hand-copied/version-sensitive
//! PyConfig struct or second initialization is needed. -I/-S/-B are mandatory.
//! Process isolation is not an OS sandbox for hostile Python source code.

use std::collections::BTreeMap;
use std::ffi::OsString;
#[cfg(unix)]
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

#[cfg(unix)]
const PYTHON_VERSION: &str = "3.11.17";
#[cfg(unix)]
const STDLIB_ZIP: &str = "python311.zip";
#[cfg(unix)]
const EXTENSION_PREFIX: &str = "libtvbox_py_";

#[derive(Debug)]
struct Invocation {
    #[cfg_attr(not(unix), allow(dead_code))]
    script: Option<PathBuf>,
    // Arguments after -I -S -B. The bootstrap restores normal Python sys.argv.
    #[cfg_attr(not(unix), allow(dead_code))]
    arguments: Vec<OsString>,
    #[cfg_attr(not(unix), allow(dead_code))]
    command_mode: bool,
}

fn invocation(arguments: Vec<OsString>) -> Result<Invocation, String> {
    if arguments.len() < 4 || arguments[0] != "-I" || arguments[1] != "-S" || arguments[2] != "-B" {
        return Err("usage: libtvbox_python_worker.so -I -S -B /absolute/worker.py [args...] (or -c code [args...])".into());
    }
    let arguments = arguments.into_iter().skip(3).collect::<Vec<_>>();
    let command_mode = arguments[0] == "-c";
    if command_mode {
        if arguments.len() < 2 {
            return Err("-c requires Python code".into());
        }
    } else if arguments[0].to_string_lossy().starts_with('-') {
        return Err("only absolute Python script paths and -c are supported".into());
    }
    let script = if command_mode {
        None
    } else {
        let path = PathBuf::from(&arguments[0]);
        if !path.is_absolute() || !path.is_file() {
            return Err("worker script must be an existing absolute regular file".into());
        }
        Some(path)
    };
    Ok(Invocation {
        script,
        arguments,
        command_mode,
    })
}

#[cfg(unix)]
fn python_home(native_dir: &Path, script: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Some(app_dir) = script.and_then(Path::parent).and_then(Path::parent) {
        candidates.push(app_dir.join("python-sdk"));
    }
    candidates.push(native_dir.join("python-sdk"));
    candidates.push(native_dir.join("../../home"));
    for candidate in &candidates {
        if candidate.join(STDLIB_ZIP).is_file() {
            return std::fs::canonicalize(candidate).map_err(|e| format!("Python home: {e}"));
        }
    }
    Err(format!(
        "missing {STDLIB_ZIP}; provision the official stored stdlib zip in one of {candidates:?}"
    ))
}

#[cfg(unix)]
fn native_modules(native_dir: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut result = BTreeMap::new();
    for entry in std::fs::read_dir(native_dir).map_err(|e| format!("native directory: {e}"))? {
        let entry = entry.map_err(|e| format!("native directory entry: {e}"))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(module) = name
            .strip_prefix(EXTENSION_PREFIX)
            .and_then(|s| s.strip_suffix(".so"))
        else {
            continue;
        };
        if module.is_empty()
            || !module
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
            || !entry.file_type().map_err(|e| e.to_string())?.is_file()
        {
            return Err(format!("invalid provisioned native module: {name}"));
        }
        result.insert(module.to_owned(), entry.path());
    }
    for required in ["_socket", "_struct", "binascii", "math", "select", "zlib"] {
        if !result.contains_key(required) {
            return Err(format!("missing APK-extracted native module {required}"));
        }
    }
    Ok(result)
}

// Encode trusted path text as a Python literal without code/string injection.
#[cfg_attr(not(unix), allow(dead_code))]
fn py_literal(text: &str) -> String {
    let mut result = String::from("'");
    for character in text.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\'' => result.push_str("\\'"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c.is_control() => result.push_str(&format!("\\u{:04x}", c as u32)),
            c => result.push(c),
        }
    }
    result.push('\'');
    result
}

#[cfg_attr(not(unix), allow(dead_code))]
fn utf8_path(path: &Path) -> Result<&str, String> {
    let text = path.to_str().ok_or("SDK paths must be valid UTF-8")?;
    if text.contains('\0') || text.contains(':') {
        return Err("Android SDK paths must not contain NUL or the sys.path ':' delimiter".into());
    }
    Ok(text)
}

#[cfg_attr(not(unix), allow(dead_code))]
fn bootstrap(modules: &BTreeMap<String, PathBuf>, command_mode: bool) -> Result<String, String> {
    let mut mapping = String::from("{");
    for (name, path) in modules {
        mapping.push_str(&py_literal(name));
        mapping.push(':');
        mapping.push_str(&py_literal(utf8_path(path)?));
        mapping.push(',');
    }
    mapping.push('}');
    let run = if command_mode {
        "_tvbox_code = _tvbox_sys.argv[2]\n_tvbox_sys.argv = ['-c'] + _tvbox_sys.argv[3:]\nexec(compile(_tvbox_code, '<string>', 'exec'), {'__name__': '__main__', '__builtins__': __builtins__})\n"
    } else {
        "_tvbox_sys.argv = _tvbox_sys.argv[1:]\nimport runpy as _tvbox_runpy\n_tvbox_runpy.run_path(_tvbox_sys.argv[0], run_name='__main__')\n"
    };
    // Only builtin/frozen imports before the finder: no zlib or other extension
    // can be required to establish the import path which finds those extensions.
    Ok(format!(
        "import sys as _tvbox_sys\nimport _frozen_importlib_external as _tvbox_external\n\
         class _TVBoxNativeFinder:\n\
         \x20   def find_spec(self, fullname, path=None, target=None):\n\
         \x20       filename = self.files.get(fullname)\n\
         \x20       if filename is None:\n\
         \x20           return None\n\
         \x20       loader = _tvbox_external.ExtensionFileLoader(fullname, filename)\n\
         \x20       return _tvbox_external.spec_from_file_location(fullname, filename, loader=loader)\n\
         _tvbox_finder = _TVBoxNativeFinder()\n\
         _tvbox_finder.files = {mapping}\n\
         _tvbox_sys.meta_path.insert(0, _tvbox_finder)\n{run}"
    ))
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::ffi::{c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;

    #[link(name = "dl")]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }
    // Bionic differs from glibc: RTLD_NOW=0, RTLD_GLOBAL=2 on ARM32, whereas
    // ARM64 uses 2 and 0x100. Use the platform's actual dlfcn.h constants.
    #[cfg(all(target_os = "android", target_pointer_width = "32"))]
    const DLOPEN_FLAGS: c_int = 0 | 2;
    #[cfg(not(all(target_os = "android", target_pointer_width = "32")))]
    const DLOPEN_FLAGS: c_int = 2 | 0x100;

    type PyBytesMain = unsafe extern "C" fn(c_int, *mut *mut c_char) -> c_int;
    type PyGetVersion = unsafe extern "C" fn() -> *const c_char;
    // wchar_t is 32 bits on both Android ARM ABIs (unlike Windows wchar_t).
    type PySetWide = unsafe extern "C" fn(*const u32);

    struct Library(*mut c_void);
    impl Library {
        fn open(path: &Path) -> Result<Self, String> {
            let path = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
            let handle = unsafe { dlopen(path.as_ptr(), DLOPEN_FLAGS) };
            if handle.is_null() {
                let message = unsafe { dlerror() };
                let message = if message.is_null() {
                    "unknown dlopen failure".into()
                } else {
                    unsafe { CStr::from_ptr(message) }
                        .to_string_lossy()
                        .into_owned()
                };
                return Err(format!("load {}: {message}", path.to_string_lossy()));
            }
            // No dlclose: CPython/extension pointers live until the child exits.
            Ok(Self(handle))
        }
        fn symbol(&self, symbol: &CStr) -> Result<*mut c_void, String> {
            let pointer = unsafe { dlsym(self.0, symbol.as_ptr()) };
            if pointer.is_null() {
                Err(format!(
                    "missing CPython ABI symbol {}",
                    symbol.to_string_lossy()
                ))
            } else {
                Ok(pointer)
            }
        }
    }

    pub fn run(invocation: Invocation) -> Result<i32, String> {
        let executable = std::env::current_exe().map_err(|e| format!("child executable: {e}"))?;
        let native_dir = executable
            .parent()
            .ok_or("child executable has no parent")?;
        let home = python_home(native_dir, invocation.script.as_deref())?;
        let modules = native_modules(native_dir)?;
        // Absolute-path preloads are necessary because the pool clears all env,
        // including LD_LIBRARY_PATH. Order is dependency-first; no JVM required.
        let python = Library::open(&native_dir.join("libpython3.11.so"))?;
        let get_version: PyGetVersion =
            unsafe { std::mem::transmute(python.symbol(c"Py_GetVersion")?) };
        let version = unsafe { get_version() };
        if version.is_null()
            || !unsafe { CStr::from_ptr(version) }
                .to_bytes()
                .starts_with(format!("{PYTHON_VERSION} ").as_bytes())
        {
            return Err(format!(
                "runner requires the pinned CPython {PYTHON_VERSION} distribution"
            ));
        }
        let mut dependency_handles = Vec::new();
        for name in [
            "libcrypto_python.so",
            "libssl_python.so",
            "libsqlite3_python.so",
            "libcrypto_chaquopy.so",
            "libssl_chaquopy.so",
            "libsqlite3_chaquopy.so",
        ] {
            let path = native_dir.join(name);
            if path.is_file() {
                dependency_handles.push(Library::open(&path)?);
            }
        }
        let set_home: PySetWide =
            unsafe { std::mem::transmute(python.symbol(c"Py_SetPythonHome")?) };
        let set_path: PySetWide = unsafe { std::mem::transmute(python.symbol(c"Py_SetPath")?) };
        let bytes_main: PyBytesMain =
            unsafe { std::mem::transmute(python.symbol(c"Py_BytesMain")?) };
        let home_text = utf8_path(&home)?;
        let search_text = format!(
            "{}:{}",
            utf8_path(&home.join(STDLIB_ZIP))?,
            utf8_path(native_dir)?
        );
        let home_wide = home_text
            .chars()
            .map(|c| c as u32)
            .chain([0])
            .collect::<Vec<_>>();
        let search_wide = search_text
            .chars()
            .map(|c| c as u32)
            .chain([0])
            .collect::<Vec<_>>();
        // CPython retains these pointers: keep the wide buffers alive until
        // Py_BytesMain returns after finalizing this one isolated interpreter.
        unsafe {
            set_home(home_wide.as_ptr());
            set_path(search_wide.as_ptr());
        }
        let mut arguments = vec![
            executable.into_os_string(),
            "-I".into(),
            "-S".into(),
            "-B".into(),
            "-c".into(),
            bootstrap(&modules, invocation.command_mode)?.into(),
        ];
        arguments.extend(invocation.arguments);
        let mut storage = arguments
            .iter()
            .map(|a| {
                CString::new(a.as_os_str().as_bytes())
                    .map_err(|_| "Python argv contains NUL".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let argc = c_int::try_from(storage.len()).map_err(|_| "Python argv count exceeds c_int")?;
        let mut pointers = storage
            .iter_mut()
            .map(|a| a.as_ptr() as *mut c_char)
            .collect::<Vec<_>>();
        pointers.push(std::ptr::null_mut());
        let status = unsafe { bytes_main(argc, pointers.as_mut_ptr()) };
        drop(dependency_handles);
        Ok(status)
    }
}

fn main() {
    let result = invocation(std::env::args_os().skip(1).collect()).and_then(|invocation| {
        #[cfg(unix)]
        {
            platform::run(invocation)
        }
        #[cfg(not(unix))]
        {
            let _ = invocation;
            Err("this standalone runner requires an Android/Linux ELF host".into())
        }
    });
    match result {
        Ok(status) => std::process::exit(status),
        Err(error) => {
            eprintln!("tvbox Python child: {error}");
            std::process::exit(127);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_pool_isolation_flags_and_explicit_entrypoint() {
        assert!(invocation(vec!["-c".into(), "pass".into()]).is_err());
        assert!(invocation(vec!["-I".into(), "-S".into(), "-B".into(), "-m".into()]).is_err());
        assert!(invocation(vec![
            "-I".into(),
            "-S".into(),
            "-B".into(),
            "worker.py".into()
        ])
        .is_err());
        let call = invocation(vec![
            "-I".into(),
            "-S".into(),
            "-B".into(),
            "-c".into(),
            "pass".into(),
        ])
        .unwrap();
        assert!(call.command_mode);
        assert_eq!(call.arguments.len(), 2);
    }
    #[test]
    fn path_literals_cannot_inject_python_code() {
        assert_eq!(py_literal("x'\\\n\t"), "'x\\'\\\\\\n\\t'");
        assert_eq!(py_literal("a\0b"), "'a\\u0000b'");
    }
    #[test]
    fn bootstrap_uses_original_extension_names_and_restores_worker_argv() {
        let code = bootstrap(&BTreeMap::new(), false).unwrap();
        assert!(code.contains("ExtensionFileLoader(fullname, filename)"));
        assert!(code.contains("_tvbox_sys.argv = _tvbox_sys.argv[1:]"));
        assert!(code.contains("    def find_spec"));
        assert!(!code.contains("import importlib.abc"));
    }
}
