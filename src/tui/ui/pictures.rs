//! The picture of a chat for the frame: its avatar from the image cache, else its generated
//! stand-in. The header and the list share one cache key, and `frame::Shade::Dimmed` asks for
//! the dimmed copy.

use std::path::PathBuf;

use ratatui::layout::Rect;
use ratatui_image::FontSize;

use crate::{
    model::{ConvId, ConvKind, Conversation},
    tui::{
        frame::{Pictures, Shade},
        images::{ImageCache, avatar_key, stand_in_key},
    },
};

/// What the picture of one chat needs, taken out of the chat, so the image cache can be
/// borrowed mutably while the list is read.
pub(super) struct ChatPicture {
    id: ConvId,
    avatar: Option<PathBuf>,
    group: bool,
    /// The whole title, for the color of the generated picture.
    title: String,
}

impl ChatPicture {
    /// The picture of `c`.
    pub(super) fn of(c: &Conversation) -> Self {
        Self {
            id: c.id.clone(),
            avatar: c.avatar.clone(),
            group: c.kind == ConvKind::Group,
            title: c.title.clone(),
        }
    }

    /// The picture with the image cache that draws it.
    pub(super) fn with<'a>(&'a self, images: &'a mut ImageCache) -> Placed<'a> {
        Placed {
            picture: self,
            images,
        }
    }
}

/// A chat picture and the image cache, as the frame places it.
pub(super) struct Placed<'a> {
    picture: &'a ChatPicture,
    images: &'a mut ImageCache,
}

impl Placed<'_> {
    /// The cache key of the avatar, for the header and the list.
    fn avatar_key(&self) -> String {
        avatar_key(&self.picture.id)
    }

    /// The cache key of the stand-in, for the header and the list.
    fn stand_in_key(&self) -> String {
        stand_in_key(self.picture.group, &self.picture.title)
    }
}

impl Pictures for Placed<'_> {
    fn size(&mut self, _shade: Shade, columns: u16, rows: u16) -> Option<(u16, u16)> {
        let path = self.picture.avatar.as_ref()?;
        self.images
            .size_for_path(&self.avatar_key(), path, columns, rows)
    }

    fn place(&mut self, shade: Shade, cells: Rect) -> bool {
        let Some(path) = &self.picture.avatar else {
            return false;
        };
        let key = self.avatar_key();
        self.images
            .place_path(&key, path, cells, shade == Shade::Dimmed)
    }

    fn stand_in_size(&mut self, _shade: Shade, columns: u16, rows: u16) -> Option<(u16, u16)> {
        let key = self.stand_in_key();
        let ChatPicture { group, title, .. } = self.picture;
        self.images
            .size_for_stand_in(&key, *group, title, columns, rows)
    }

    fn place_stand_in(&mut self, shade: Shade, cells: Rect) {
        let key = self.stand_in_key();
        self.images
            .place_stand_in(&key, cells, shade == Shade::Dimmed);
    }

    fn font_size(&self) -> FontSize {
        self.images.font_size()
    }

    fn shows_pictures(&self) -> bool {
        self.images.shows_pictures()
    }
}
