pub mod cpu_pool;
pub mod crypto;
pub mod crypto_host;
pub mod jar;
mod jar_sdk;
mod python_ipc;
pub mod python_pool;
pub mod python_uds;
pub mod quickjs;
pub mod resources;
pub mod rsa_host;
pub mod scheduler;
mod subprocess;
pub mod topology;

pub use cpu_pool::{CpuPool, CpuPoolError};
pub use jar::{
    JarArtifact, JarCache, JarCall, JarError, JarOutput, JarPlatform, JarPool, JarProxy,
    JarReference, JarSource, JarTicket, MAX_JAR_BYTES, MAX_JAR_JSON_BYTES, MAX_JAR_PENDING,
    MAX_JAR_PROXY_BYTES, MAX_JAR_QUEUED_BYTES, MAX_JAR_SOURCES, MAX_JAR_WORKERS,
};
pub use python_pool::{
    PythonPool, PythonPoolError, PythonRequest, WorkerCommand, DEFAULT_PYTHON_TIMEOUT,
    MAX_IPC_FRAME_BYTES, MAX_PYTHON_WORKERS,
};
pub use python_uds::{
    PythonCall, PythonCapability, PythonHost, PythonHostContext, PythonHostRequest, PythonMethod,
    PythonModule, PythonSource, PythonUdsConfig, PythonUdsError, PythonUdsPool,
    UnsupportedPythonHost, MAX_PYTHON_UDS_CONFIG_BYTES, MAX_PYTHON_UDS_MODULES,
    MAX_PYTHON_UDS_MODULE_BYTES, MAX_PYTHON_UDS_PENDING, MAX_PYTHON_UDS_SOURCES,
    MAX_PYTHON_UDS_SOURCE_BYTES, PYTHON_UDS_TIMEOUT, PYTHON_UDS_WORKER,
};
pub use quickjs::{
    QuickJsEntry, QuickJsError, QuickJsForeground, QuickJsHost, QuickJsHostContext,
    QuickJsHostError, QuickJsMethod, QuickJsOutput, QuickJsPool, QuickJsSource, QuickJsTask,
    UnsupportedQuickJsHost, MAX_QUICKJS_CONTEXTS_PER_WORKER, MAX_QUICKJS_JOBS,
    MAX_QUICKJS_JSON_BYTES, MAX_QUICKJS_MODULE_BYTES, MAX_QUICKJS_PENDING,
    MAX_QUICKJS_QUEUED_BYTES, MAX_QUICKJS_SOURCE_BYTES, MAX_QUICKJS_WORKERS, QUICKJS_MEMORY_LIMIT,
    QUICKJS_STACK_LIMIT, QUICKJS_TIMEOUT, QUICKJS_WORKER_STACK,
};
pub use scheduler::{
    worker_count, worker_count_for_cores, CancellationToken, Generation, HostOutcome, HostResult,
    HostTask, Priority, Request, RequestId, Scheduler, SchedulerError, SchedulerLimits, Source,
    Task, TaskError, TaskHandle,
};
pub use topology::{DeviceTopology, MAX_SUPPORTED_THREADS, STACK_SIZE_32BIT, STACK_SIZE_64BIT};

#[repr(u8)]
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Engine {
    Jar = 1,
    QuickJs = 2,
    Python = 3,
}

pub fn engine(api: &str) -> Option<Engine> {
    let api = api.trim();
    if api.is_empty() || api.len() > 65536 || api.chars().any(char::is_control) {
        return None;
    }
    // A script name in a redirect URL, auth parameter or fragment must not change
    // the type of the outer module. Preserve the original API string for its loader.
    let path = api.split(['?', '#', '|']).next()?;
    let name = path.rsplit('/').next()?;
    let ext = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    Some(
        if ext.eq_ignore_ascii_case("js") || ext.eq_ignore_ascii_case("mjs") {
            Engine::QuickJs
        } else if ext.eq_ignore_ascii_case("py") {
            Engine::Python
        } else {
            Engine::Jar
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_by_module_not_query_or_title() {
        for api in [
            "csp_Film",
            "csp_Java?next=module.py",
            "https://example.invalid/a.pyx",
            "https://example.invalid/api?module=.js",
        ] {
            assert_eq!(engine(api), Some(Engine::Jar));
        }
        for api in [
            "./模块.js?url=x.py",
            "https://example.invalid/JS.MJS#build",
            "a.JS|ua",
        ] {
            assert_eq!(engine(api), Some(Engine::QuickJs));
        }
        assert_eq!(engine("./module.PY?asset=a.js"), Some(Engine::Python));
        assert_eq!(engine("\0.js"), None);
        assert_eq!(engine(" "), None);
    }
}
