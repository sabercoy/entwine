//! Adding programs to the library from the window: what's in a file or
//! folder that's dropped (`addition`), the Add to Library form that asks
//! how to add it (`form`), and the Recent tab, where each one waits its
//! turn and shows how adding it went (`recent`). The command line adds the
//! same way, without the form (see `ops::plan_add`).

pub mod addition;
pub mod form;
pub mod recent;
