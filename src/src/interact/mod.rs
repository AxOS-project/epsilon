pub mod macros;
mod multi_select;
mod paging;
mod prompt;
mod select;
#[cfg(not(test))]
mod theme;
#[cfg(test)]
pub mod theme;

pub use multi_select::AmeMultiSelect;
pub use paging::page_string;
pub use prompt::AmePrompt;
pub use select::AmeFuzzySelect;

pub trait Interact {
    type Result;

    fn interact(&mut self) -> Self::Result;
}

pub trait InteractOpt: Interact {
    fn interact_opt(&mut self) -> Option<Self::Result>;
}
