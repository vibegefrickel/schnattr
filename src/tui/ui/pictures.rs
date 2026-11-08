//! The picture of a chat for the frame: its avatar from the image cache, else its generated
//! stand-in, under the cache key of the place (`frame::Shade`).

use std::path::PathBuf;

use ratatui::{Frame, layout::Rect};
use ratatui_image::FontSize;

use crate::{
    model::{ConvId, ConvKind, Conversation},
    tui::{
        frame::{Pictures, Shade},
        images::{
            ImageCache, avatar_key, dimmed_list_stand_in_key, list_avatar_key, list_stand_in_key,
            stand_in_key,
        },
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
    /// The cache key of the avatar: one entry for the header and one for the list. The cache
    /// finds the dimmed form of the list entry itself.
    fn avatar_key(&self, shade: Shade) -> String {
        match shade {
            Shade::Header => avatar_key(&self.picture.id),
            Shade::Bright | Shade::Dimmed => list_avatar_key(&self.picture.id),
        }
    }

    /// The cache key of the stand-in: one entry for each place.
    fn stand_in_key(&self, shade: Shade) -> String {
        let ChatPicture { group, title, .. } = self.picture;
        match shade {
            Shade::Header => stand_in_key(*group, title),
            Shade::Bright => list_stand_in_key(*group, title),
            Shade::Dimmed => dimmed_list_stand_in_key(*group, title),
        }
    }
}

impl Pictures for Placed<'_> {
    fn size(&mut self, shade: Shade, columns: u16, rows: u16) -> Option<(u16, u16)> {
        let path = self.picture.avatar.as_ref()?;
        self.images
            .size_for_path(&self.avatar_key(shade), path, columns, rows)
    }

    fn place(&mut self, frame: &mut Frame<'_>, shade: Shade, cells: Rect) -> bool {
        let Some(path) = &self.picture.avatar else {
            return false;
        };
        let key = self.avatar_key(shade);
        if shade == Shade::Dimmed {
            return self.images.render_path_dimmed(frame, &key, path, cells);
        }
        self.images.render_path(frame, &key, path, cells);
        true
    }

    fn stand_in_size(&mut self, shade: Shade, columns: u16, rows: u16) -> Option<(u16, u16)> {
        let key = self.stand_in_key(shade);
        let ChatPicture { group, title, .. } = self.picture;
        self.images
            .size_for_stand_in(&key, *group, title, columns, rows)
    }

    fn place_stand_in(&mut self, frame: &mut Frame<'_>, shade: Shade, cells: Rect) {
        let key = self.stand_in_key(shade);
        self.images.render_stand_in(frame, &key, cells);
    }

    fn font_size(&self) -> FontSize {
        self.images.font_size()
    }
}
