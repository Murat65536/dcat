use std::path::Path;

use image::{RgbaImage, imageops::FilterType};

// Decoded RGBA8 image ready for upload
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl TextureImage {
    pub fn solid(rgba: [u8; 4]) -> Self {
        Self {
            width: 1,
            height: 1,
            pixels: rgba.to_vec(),
        }
    }

    // Used when a material has no diffuse texture or it fails to load. It's
    // multiplied by the material's color, so white leaves that unchanged.
    pub fn default_diffuse() -> Self {
        Self::solid([255, 255, 255, 255])
    }

    // Normal map that leaves surface normals unchanged
    pub fn flat_normal() -> Self {
        Self::solid([127, 127, 255, 255])
    }

    pub fn from_file(path: &Path) -> Result<Self, image::ImageError> {
        Ok(Self::from_rgba(image::open(path)?.into_rgba8()))
    }

    pub fn from_memory(bytes: &[u8]) -> Result<Self, image::ImageError> {
        Ok(Self::from_rgba(
            image::load_from_memory(bytes)?.into_rgba8(),
        ))
    }

    pub fn from_rgba(image: RgbaImage) -> Self {
        Self {
            width: image.width(),
            height: image.height(),
            pixels: image.into_raw(),
        }
    }

    pub fn has_transparency(&self) -> bool {
        self.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] < 255)
    }

    // Shrink to fit within max_dimension on both axes, keeping the aspect ratio
    pub fn fit_within(self, max_dimension: u32) -> Self {
        if self.width <= max_dimension && self.height <= max_dimension {
            return self;
        }

        let scale = max_dimension as f32 / self.width.max(self.height) as f32;
        let width = ((self.width as f32 * scale) as u32).clamp(1, max_dimension);
        let height = ((self.height as f32 * scale) as u32).clamp(1, max_dimension);
        self.resized(width, height)
    }

    // This image with the opacity another one holds as its alpha. That's the
    // other's own alpha if it uses it, or else its brightness.
    pub fn with_opacity(self, opacity: Self) -> Self {
        let from_alpha = opacity.has_transparency();
        // Keep the detail of both
        let width = self.width.max(opacity.width);
        let height = self.height.max(opacity.height);
        let mut image = self.resized(width, height);
        let opacity = opacity.resized(width, height);

        let pixels = image.pixels.as_chunks_mut::<4>().0;
        for (pixel, opacity) in pixels.iter_mut().zip(opacity.pixels.as_chunks::<4>().0) {
            // Opacity maps are greyscale, so any channel is the brightness
            pixel[3] = if from_alpha { opacity[3] } else { opacity[0] };
        }
        image
    }

    fn resized(self, width: u32, height: u32) -> Self {
        if (self.width, self.height) == (width, height) {
            return self;
        }
        let image = RgbaImage::from_raw(self.width, self.height, self.pixels)
            .expect("pixel buffer matches dimensions");
        Self::from_rgba(image::imageops::resize(
            &image,
            width,
            height,
            FilterType::Triangle,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparency_detection() {
        assert!(!TextureImage::default_diffuse().has_transparency());
        assert!(TextureImage::solid([0, 0, 0, 254]).has_transparency());
    }

    #[test]
    fn loads_fixture_texture() {
        let texture =
            TextureImage::from_file(Path::new("tests/fixtures/spot/spot_texture.png")).unwrap();
        assert!(texture.width > 0 && texture.height > 0);
        assert_eq!(
            texture.pixels.len(),
            (texture.width * texture.height * 4) as usize
        );
    }

    #[test]
    fn fit_within_preserves_aspect() {
        let texture = TextureImage::from_rgba(RgbaImage::new(400, 100)).fit_within(200);
        assert_eq!((texture.width, texture.height), (200, 50));
        assert_eq!(texture.pixels.len(), 200 * 50 * 4);

        let small = TextureImage::default_diffuse().fit_within(200);
        assert_eq!(small, TextureImage::default_diffuse());
    }

    #[test]
    fn opacity_becomes_alpha() {
        let alphas = |image: &TextureImage| -> Vec<u8> {
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3])
                .collect()
        };
        let row = |pixels: &[[u8; 4]]| TextureImage {
            width: pixels.len() as u32,
            height: 1,
            pixels: pixels.concat(),
        };

        // From the brightness of a greyscale map, at the larger size of the two
        let color = TextureImage::solid([10, 20, 30, 255]);
        let grey = row(&[[0, 0, 0, 255], [90, 90, 90, 255]]);
        let combined = color.clone().with_opacity(grey);
        assert_eq!((combined.width, combined.height), (2, 1));
        assert_eq!(combined.pixels[..3], [10, 20, 30]);
        assert_eq!(combined.pixels[4..7], [10, 20, 30]);
        assert_eq!(alphas(&combined), [0, 90]);

        // From alpha where there is some
        let with_alpha = row(&[[200, 200, 200, 40], [200, 200, 200, 255]]);
        assert_eq!(alphas(&color.with_opacity(with_alpha)), [40, 255]);
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(TextureImage::from_file(Path::new("does/not/exist.png")).is_err());
    }
}
