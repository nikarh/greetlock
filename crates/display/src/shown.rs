//! What is on the displays, for who doesn't draw there.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use drm::control::{Device as _, framebuffer};

/// All graphics cards, open. The kernel leaves the last picture on the displays until nobody has the card open any more,
/// and then draws its console.
pub struct Shown(Vec<Card>);

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl drm::control::Device for Card {}

/// As long as this is there nobody else can draw, and the kernel doesn't either.
pub struct Held(Shown);

impl Held {
    pub fn shown(&self) -> &Shown {
        &self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.let_go();
    }
}

impl Shown {
    /// All cards, for who only looks.
    pub fn open() -> io::Result<Self> {
        let shown = Self::open_all()?;
        // Whoever opens a card that has no master becomes it, and then nobody else could draw
        shown.let_go();
        Ok(shown)
    }

    /// While nobody draws, as right after another terminal has come to the screen. An error if somebody does.
    pub fn hold() -> io::Result<Held> {
        let held = Held(Self::open_all()?);
        for card in &held.0.0 {
            drm::Device::acquire_master_lock(card)?;
        }
        Ok(held)
    }

    fn let_go(&self) {
        for card in &self.0 {
            let _ = drm::Device::release_master_lock(card);
        }
    }

    fn open_all() -> io::Result<Self> {
        let mut cards = Vec::new();
        let mut entries = std::fs::read_dir("/dev/dri")?.collect::<io::Result<Vec<_>>>()?;
        // Always in the same order, since pictures are compared
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            if !entry.file_name().to_string_lossy().starts_with("card") {
                continue;
            }
            match File::open(entry.path()) {
                Ok(file) => cards.push(Card(file)),
                Err(error) => tracing::warn!("can't open {}: {error}", entry.path().display()),
            }
        }
        Ok(Self(cards))
    }

    /// The number of the picture on each display, as far as there is one.
    #[must_use]
    pub fn pictures(&self) -> Vec<Option<framebuffer::Handle>> {
        let on_card = |card: &Card| {
            let resources = card.resource_handles().ok()?;
            let shown = |crtc| card.get_crtc(crtc).ok()?.framebuffer();
            Some(resources.crtcs().iter().copied().map(shown).collect())
        };
        self.0
            .iter()
            .filter_map(on_card)
            .flat_map(|on_card: Vec<_>| on_card)
            .collect()
    }
}
