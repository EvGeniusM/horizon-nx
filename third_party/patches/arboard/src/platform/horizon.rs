// Horizon addition: Nintendo Switch (Horizon) has no system clipboard service reachable from
// homebrew. Every operation reports the clipboard as unsupported; horizon-client-input already
// treats a failed `Clipboard::new()` as "no system clipboard" and falls back to its internal
// pasteboard.

use std::{borrow::Cow, path::PathBuf};

#[cfg(feature = "image-data")]
use crate::ImageData;
use crate::Error;

pub(crate) struct Clipboard;

pub(crate) struct Get<'clipboard> {
	#[allow(dead_code)]
	clipboard: &'clipboard mut Clipboard,
}

pub(crate) struct Set<'clipboard> {
	#[allow(dead_code)]
	clipboard: &'clipboard mut Clipboard,
}

pub(crate) struct Clear<'clipboard> {
	#[allow(dead_code)]
	clipboard: &'clipboard mut Clipboard,
}

impl Clipboard {
	pub(crate) fn new() -> Result<Self, Error> {
		Err(Error::ClipboardNotSupported)
	}
}

impl<'clipboard> Get<'clipboard> {
	pub(crate) fn new(clipboard: &'clipboard mut Clipboard) -> Self {
		Self { clipboard }
	}

	pub(crate) fn text(self) -> Result<String, Error> {
		Err(Error::ClipboardNotSupported)
	}

	#[cfg(feature = "image-data")]
	pub(crate) fn image(self) -> Result<ImageData<'static>, Error> {
		Err(Error::ClipboardNotSupported)
	}

	pub(crate) fn html(self) -> Result<String, Error> {
		Err(Error::ClipboardNotSupported)
	}

	pub(crate) fn file_list(self) -> Result<Vec<PathBuf>, Error> {
		Err(Error::ClipboardNotSupported)
	}
}

impl<'clipboard> Set<'clipboard> {
	pub(crate) fn new(clipboard: &'clipboard mut Clipboard) -> Self {
		Self { clipboard }
	}

	pub(crate) fn text(self, _text: Cow<'_, str>) -> Result<(), Error> {
		Err(Error::ClipboardNotSupported)
	}

	pub(crate) fn html(self, _html: Cow<'_, str>, _alt_text: Option<Cow<'_, str>>) -> Result<(), Error> {
		Err(Error::ClipboardNotSupported)
	}

	#[cfg(feature = "image-data")]
	pub(crate) fn image(self, _image: ImageData) -> Result<(), Error> {
		Err(Error::ClipboardNotSupported)
	}

	pub(crate) fn file_list(self, _file_list: &[impl AsRef<std::path::Path>]) -> Result<(), Error> {
		Err(Error::ClipboardNotSupported)
	}
}

impl<'clipboard> Clear<'clipboard> {
	pub(crate) fn new(clipboard: &'clipboard mut Clipboard) -> Self {
		Self { clipboard }
	}

	pub(crate) fn clear(self) -> Result<(), Error> {
		Err(Error::ClipboardNotSupported)
	}
}
