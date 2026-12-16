//! Gaia's step kit: how a build step is written as a Daedalus node.
//!
//! Every step does the same three things, and this crate does them:
//!
//! 1. **Key.** A step's key is a digest of its node kind, its node version,
//!    its config and its inputs' digests ([`KeyBuilder`]). The same inputs
//!    give the same key on any machine.
//! 2. **Look up or make.** [`Step::look_up_or_make`] asks the content store
//!    for the key. When the entry is there and every output it names passes
//!    the check, those references are returned and the body never runs.
//!    Otherwise the body runs in a fresh output directory ([`Work`]), the
//!    outputs are committed, and only then is the entry written.
//! 3. **Tools.** [`Work::run`] runs one tool process ([`Tool`]) with a fixed
//!    argument list and environment, streams its output into bounded tails,
//!    kills its whole process group when the run is cancelled, and turns a
//!    failed exit into a [`StepError`] that names the step. Each run's whole
//!    output goes to a run log file next to the store ([`logs_dir`]), which
//!    a failed step keeps.
//! 4. **Step record.** Each look-up-or-make that ends with outputs, and each
//!    one whose body fails, adds a line to `steps.log` in the same
//!    directory: hit or made, the key, the outputs, and a [`Report`] (the
//!    CPU time of its tools, the job count, the details its body reported
//!    with [`Work::detail`]). See [`step_records`]. It is a log: no step
//!    reads it.
//!
//! 5. **Jobs.** A build's job count is one budget for all its steps
//!    ([`jobs`]): a tool that compiles is given the process's pool
//!    ([`Tool::jobs`]) and its step holds one job of it while it runs.
//!
//! What a step does not do: retry, time out, schedule or keep state.
//! Retries and stopping are Daedalus step policy; the store is the only state.
//!
//! ```ignore
//! #[node(id = "gaia.example", inputs(store, source), outputs(out))]
//! fn example(store: &str, source: &str, cx: &Ctx) -> Result<String, StepError> {
//!     let store = Store::open(store).map_err(StepError::store("gaia.example"))?;
//!     let key = KeyBuilder::new("gaia.example", 1).input("source", digest).finish();
//!     let made = Step::new(&store, cx, "gaia.example", key)
//!         .look_up_or_make(&[("out", Path::new("out"))], |work| {
//!             work.run(&Tool::new("/usr/bin/tool").arg(work.dir().join("out")))?;
//!             Ok(())
//!         })?;
//!     Ok(made.outputs["out"].to_string())
//! }
//! ```

mod error;
mod guard;
pub mod jobs;
mod key;
mod log;
pub mod pins;
pub mod slack;
mod step;
mod tool;
mod version;

pub use daedalus_cpu_author::Ctx;
pub use error::{ErrorKind, StepError, code, whole_reason};
pub use gaia_store::{Check, Digest, ObjectRef, StepKey, Store};
pub use key::KeyBuilder;
pub use log::{
    Report, StepRecord, logs_dir, now_ns, step_records, step_records_from, thread_cpu_ns,
};
pub use step::{Made, Step, Work};
pub use tool::{Stream, Tool, ToolOutput};
pub use version::once_per_process;

/// The program `name` of an image's own host tools, for a step that makes
/// part of the image with it: from the tree `tools` (a build's host tools,
/// or their seed with them under `host/`) when the image has one, and then
/// from nowhere else; else the path `given`. `line` is the configuration
/// line that makes the build provide the program, for the error.
///
/// # Errors
///
/// Host tools without the program, naming the line to add; or neither.
pub fn image_tool(
    store: &Store,
    tools: Option<&ObjectRef>,
    given: Option<&str>,
    name: &str,
    line: &str,
) -> Result<std::path::PathBuf, String> {
    match (tools, given) {
        (Some(tools), _) => {
            let root = store.path(tools);
            ["host/sbin", "host/bin", "sbin", "bin"]
                .iter()
                .map(|dir| root.join(dir).join(name))
                .find(|path| path.is_file())
                .ok_or_else(|| {
                    // Short: a failure's reason is kept to one line.
                    format!("no {name} in the image's host tools: add `{line}` to its OS fragment")
                })
        }
        (None, Some(path)) if !path.is_empty() => Ok(path.into()),
        (None, _) => Err(format!(
            "no {name}: the image has no OS build to make it, and none is given as a tool"
        )),
    }
}
