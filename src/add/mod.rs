//! Adding programs to the library from the window: the Add to Library form
//! that asks how to add what was dropped (`form`), and the Recent tab,
//! where each one waits its turn and shows how adding it went (`recent`).
//! What's in a dropped file or folder is worked out by `crate::addition`,
//! which the command line uses too: it adds the same way, without the form
//! (see `ops::plan_add`).

pub mod form;
pub mod recent;
