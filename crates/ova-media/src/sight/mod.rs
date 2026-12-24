//! Cameras and screens.
//!
//! [`Sight`] is what the rest of the program knows of them: pictures, in whatever
//! layout the system gives them. What talks to the system is behind it.
//!
//! A camera or a screen at work is a [`Film`]. It belongs to the thread that opened
//! it, which asks for pictures one after the other: a system that is slow slows
//! nothing else down.

use std::time::Duration;

use crate::video::Raw;
use crate::{Device, MediaError};

/// The pictures wanted. What comes is near that, not exactly that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wish {
    /// Size in pixels.
    pub size: (u32, u32),
    /// How many a second.
    pub rate: u32,
}

/// A camera or a screen at work, until this is dropped.
pub trait Film {
    /// Wait for the next picture, `patience` at most, and show it to `seen`. Returns
    /// whether there was one: a screen on which nothing moves may give none.
    ///
    /// # Errors
    /// [`MediaError::Device`] if there will be no other: unplugged, say.
    fn next(
        &mut self,
        patience: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> Result<bool, MediaError>;
}

/// A way to see.
pub trait Sight: Send + Sync + std::fmt::Debug {
    /// The cameras there are, the usual one first.
    ///
    /// # Errors
    /// [`MediaError::Device`] if the system does not say.
    fn cameras(&self) -> Result<Vec<Device>, MediaError>;

    /// What can be shared of the screen, the most usual first.
    ///
    /// # Errors
    /// [`MediaError::Device`] if nothing can.
    fn screens(&self) -> Result<Vec<Device>, MediaError>;

    /// Film with a camera, by its id; empty for the usual one.
    ///
    /// # Errors
    /// [`MediaError::Device`] if it cannot be used.
    fn film_camera(&self, id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError>;

    /// Film a screen, by its id; empty for the usual one.
    ///
    /// # Errors
    /// [`MediaError::Device`] if it cannot be seen.
    fn film_screen(&self, id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError>;
}

/// The cameras and screens of this computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemSight;

impl Sight for SystemSight {
    fn cameras(&self) -> Result<Vec<Device>, MediaError> {
        Ok(Vec::new())
    }

    fn screens(&self) -> Result<Vec<Device>, MediaError> {
        Ok(Vec::new())
    }

    fn film_camera(&self, _id: &str, _wish: Wish) -> Result<Box<dyn Film>, MediaError> {
        Err(MediaError::Device("aucune caméra".into()))
    }

    fn film_screen(&self, _id: &str, _wish: Wish) -> Result<Box<dyn Film>, MediaError> {
        Err(MediaError::Device("aucun écran".into()))
    }
}
