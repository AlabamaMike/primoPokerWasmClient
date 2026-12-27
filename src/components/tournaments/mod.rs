// Tournaments: the public list, the create dialog and the detail page with
// registration and the creator's controls. The table itself is the normal
// table page at `/game/<tournament id>`.
pub mod create;
pub mod detail;
pub mod list;
pub mod util;

pub use detail::TournamentPage;
pub use list::TournamentsPage;
