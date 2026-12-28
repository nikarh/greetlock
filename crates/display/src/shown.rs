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

impl Shown {
    pub fn open() -> io::Result<Self> {
        let mut cards = Vec::new();
        for entry in std::fs::read_dir("/dev/dri")? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("card") {
                continue;
            }
            match File::open(entry.path()) {
                Ok(file) => cards.push(Card(file)),
                Err(error) => tracing::warn!("can't open {}: {error}", entry.path().display()),
            }
        }
        for card in &cards {
            // Whoever opens a card that has none is its master, and then nobody else could draw
            let _ = drm::Device::release_master_lock(card);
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
