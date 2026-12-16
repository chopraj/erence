mod diff_view;
pub(super) use diff_view::wrapped_height;
pub(super) mod footer;
pub mod modal;
mod sidebar;

pub use diff_view::{render_diff, render_empty_state};
pub use footer::truncate_path;
pub use modal::{
    FilePickerItem, FileStatus as ModalFileStatus, KeyBind, KeyBindSection, Modal, ModalContent,
    ModalResult,
};

pub use crate::command::diff::global_search::GlobalSearchState;
