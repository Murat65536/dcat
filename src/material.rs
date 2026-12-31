use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use asset_importer::{
    Scene,
    material::{Material as SceneMaterial, TextureType},
    texture::TextureDataRef,
};
use typed_path::{Utf8Component, Utf8WindowsPath};

use crate::texture::TextureImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
}

// How to read a file's vertex colors
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VertexColors {
    Ignored,
    Srgb,
    Linear,
}

pub struct Material {
    pub base_color: [f32; 4],
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub specular_strength: f32,
    pub shininess: f32,
    pub vertex_colors: VertexColors,
    // Indices into ModelData::textures
    pub diffuse: usize,
    pub normal: usize,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            base_color: [1.0; 4],
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            specular_strength: 0.0,
            shininess: 32.0,
            vertex_colors: VertexColors::Srgb,
            diffuse: 0,
            normal: 0,
        }
    }
}

pub struct ModelTexture {
    pub image: TextureImage,
    // Color data is stored in sRGB; normal maps are linear
    pub srgb: bool,
}

#[derive(Clone, Copy, Default)]
pub struct TextureOverrides<'a> {
    pub diffuse: Option<&'a Path>,
    pub normal: Option<&'a Path>,
}

pub fn diffuse_uv_channel(scene: &Scene) -> usize {
    scene
        .materials()
        .filter_map(|material| {
            material
                .texture(TextureType::BaseColor, 0)
                .or_else(|| material.texture(TextureType::Diffuse, 0))
        })
        .map(|texture| texture.uv_index as usize)
        .find(|&channel| channel > 0)
        .unwrap_or(0)
}

// The materials, and the textures they index
pub fn load_materials(
    scene: &Scene,
    model_dir: &Path,
    overrides: TextureOverrides,
) -> (Vec<Material>, Vec<ModelTexture>) {
    let mut textures = TextureLoader::new(scene);
    let texture_source = |material: &SceneMaterial, types: &[TextureType]| {
        types
            .iter()
            .find_map(|&texture_type| material.texture(texture_type, 0))
            .and_then(|texture| resolve_texture_path(model_dir, &texture.path, scene))
    };
    let override_source = |path: Option<&Path>| path.map(TextureSource::from_argument);

    let mut materials: Vec<Material> = scene
        .materials()
        .enumerate()
        .map(|(index, material)| {
            let diffuse = override_source(overrides.diffuse).or_else(|| {
                texture_source(&material, &[TextureType::Diffuse, TextureType::BaseColor])
            });
            let normal = override_source(overrides.normal).or_else(|| {
                texture_source(&material, &[TextureType::Normals, TextureType::Height])
            });
            let opacity = texture_source(&material, &[TextureType::Opacity]);

            let has_opacity_texture = opacity.is_some();
            let mut result = Material {
                diffuse: textures.load_with_opacity(diffuse, opacity, TextureRole::Diffuse),
                normal: textures.load(normal, TextureRole::Normal),
                ..material_properties(&material)
            };
            if has_opacity_texture && result.alpha_mode == AlphaMode::Opaque {
                result.alpha_mode = texture_alpha_mode(&textures.textures[result.diffuse].image);
            }

            // Only glTF says to multiply the two. Elsewhere the colors are often a
            // copy of the texture, or data for a game.
            let textured =
                textures.textures[result.diffuse].image != TextureImage::default_diffuse();
            if textured && result.vertex_colors == VertexColors::Srgb {
                result.vertex_colors = VertexColors::Ignored;
            }
            let colored = || {
                scene
                    .meshes()
                    .any(|mesh| mesh.material_index() == index && mesh.has_vertex_colors(0))
            };
            if is_placeholder(&material, &result) && (textured || colored()) {
                result.base_color = [1.0; 4];
            }
            result
        })
        .collect();

    if materials.is_empty() {
        materials.push(Material {
            diffuse: textures.load(override_source(overrides.diffuse), TextureRole::Diffuse),
            normal: textures.load(override_source(overrides.normal), TextureRole::Normal),
            ..Material::default()
        });
    }
    (materials, textures.textures)
}

// Assimp's stand-in for a missing material, which would darken other colors
fn is_placeholder(material: &SceneMaterial, properties: &Material) -> bool {
    let [r, g, b, _] = properties.base_color;
    properties.vertex_colors != VertexColors::Linear
        && matches!(material.name().as_str(), "" | "DefaultMaterial")
        && r == g
        && g == b
        && (r == 0.6 || r == 0.8)
}

fn texture_alpha_mode(image: &TextureImage) -> AlphaMode {
    if !image.has_transparency() {
        return AlphaMode::Opaque;
    }
    // Soft edges at most make a cutout, as blending doesn't sort the
    // surfaces within a mesh
    let pixels = image.pixels.as_chunks::<4>().0;
    let partial = pixels.iter().filter(|p| (16..240).contains(&p[3])).count();
    if partial * 10 < pixels.len() {
        AlphaMode::Mask
    } else {
        AlphaMode::Blend
    }
}

fn material_properties(material: &SceneMaterial) -> Material {
    let mut result = Material::default();

    if let Some(color) = material.base_color().or_else(|| {
        material
            .diffuse_color()
            .map(|c| asset_importer::Color4D::new(c.x, c.y, c.z, 1.0))
    }) {
        result.base_color = [color.x, color.y, color.z, color.w];
    }
    // Zero comes from exporters that write transparency instead, like "Tr 1.0"
    let opacity = material
        .opacity()
        .filter(|&opacity| opacity > 0.0)
        .unwrap_or(1.0);
    // Not multiplied, as glTF's opacity is its base color's alpha again
    result.base_color[3] = result.base_color[3].min(opacity);

    let gltf_alpha_mode = material
        .get_string_property_str("$mat.gltf.alphaMode")
        .ok()
        .flatten();
    if gltf_alpha_mode.is_some() {
        result.vertex_colors = VertexColors::Linear;
    }
    result.alpha_mode = match gltf_alpha_mode.as_deref() {
        Some("MASK") => AlphaMode::Mask,
        Some("BLEND") => AlphaMode::Blend,
        // glTF ignores alpha unless the material asks for it
        Some(_) => AlphaMode::Opaque,
        None if opacity < 1.0 => AlphaMode::Blend,
        None => AlphaMode::Opaque,
    };
    if let Ok(Some(cutoff)) = material.get_float_property_str("$mat.gltf.alphaCutoff") {
        result.alpha_cutoff = cutoff;
    }

    let mut specular = 0.0f32;
    if let Some(shininess) = material.shininess().filter(|&s| s > 0.0) {
        result.shininess = shininess.clamp(8.0, 256.0);
        specular = specular.max(0.2);
    }
    for strength in [
        material.shininess_strength(),
        material.reflectivity(),
        material
            .specular_color()
            .map(|color| color.x.max(color.y).max(color.z)),
        material.metallic_factor(),
    ]
    .into_iter()
    .flatten()
    {
        specular = specular.max(strength.clamp(0.0, 1.0));
    }
    if let Some(roughness) = material.roughness_factor() {
        let smoothness = 1.0 - roughness.clamp(0.0, 1.0);
        result.shininess = (smoothness * 120.0 + 8.0).clamp(8.0, 256.0);
        specular = specular.max(smoothness * 0.35);
    }
    result.specular_strength = specular;

    result
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TextureSource {
    File(PathBuf),
    // Index into the scene's embedded textures
    Embedded(usize),
}

impl TextureSource {
    // "*N" refers to embedded texture N, anything else is a file
    fn parse_embedded(path: &str) -> Option<Self> {
        path.strip_prefix('*')?.parse().ok().map(Self::Embedded)
    }

    fn from_argument(path: &Path) -> Self {
        path.to_str()
            .and_then(Self::parse_embedded)
            .unwrap_or_else(|| Self::File(path.to_path_buf()))
    }
}

// Windows rules split on both \ and /
fn file_name(path: &str) -> &str {
    Utf8WindowsPath::new(path).file_name().unwrap_or(path)
}

// Paths are often from the authoring machine, so also look next to the model
fn resolve_texture_path(model_dir: &Path, path: &str, scene: &Scene) -> Option<TextureSource> {
    if path.is_empty() {
        return None;
    }
    if let Some(source) = TextureSource::parse_embedded(path) {
        return Some(source);
    }

    let name = file_name(path);
    if let Some(index) = scene.textures().position(|texture| {
        texture
            .filename_str()
            .is_some_and(|embedded| embedded == path || file_name(&embedded) == name)
    }) {
        return Some(TextureSource::Embedded(index));
    }

    Some(TextureSource::File(resolve_file_path(model_dir, path)))
}

fn resolve_file_path(model_dir: &Path, path: &str) -> PathBuf {
    let native = Path::new(path);
    if native.is_absolute() && native.exists() {
        return native.to_path_buf();
    }

    let written = Utf8WindowsPath::new(path);

    // From another machine: C:\..., \\server\... or /home/...
    if written.has_root() || written.components().has_prefix() {
        return model_dir.join(file_name(path));
    }

    model_dir.join(
        written
            .components()
            .map(|component| component.as_str())
            .collect::<PathBuf>(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TextureRole {
    Diffuse,
    Normal,
}

struct TextureLoader<'a> {
    scene: &'a Scene,
    textures: Vec<ModelTexture>,
    // By the texture, the one holding its opacity, and what it's for
    cache: HashMap<(Option<TextureSource>, Option<TextureSource>, TextureRole), usize>,
}

impl<'a> TextureLoader<'a> {
    fn new(scene: &'a Scene) -> Self {
        Self {
            scene,
            textures: Vec::new(),
            cache: HashMap::new(),
        }
    }

    fn load(&mut self, source: Option<TextureSource>, role: TextureRole) -> usize {
        self.load_with_opacity(source, None, role)
    }

    fn load_with_opacity(
        &mut self,
        source: Option<TextureSource>,
        opacity: Option<TextureSource>,
        role: TextureRole,
    ) -> usize {
        // Often the same file, with the opacity already in its alpha
        let opacity = opacity.filter(|opacity| source.as_ref() != Some(opacity));
        let key = (source, opacity, role);
        if let Some(&index) = self.cache.get(&key) {
            return index;
        }

        let fallback = match role {
            TextureRole::Diffuse => TextureImage::default_diffuse,
            TextureRole::Normal => TextureImage::flat_normal,
        };
        let mut image = match &key.0 {
            None => fallback(),
            Some(source) => self.decode(source).unwrap_or_else(|error| {
                eprintln!("Warning: {error}, using a default texture");
                fallback()
            }),
        };
        if let Some(opacity) = &key.1 {
            match self.decode(opacity) {
                Ok(opacity) => image = image.with_opacity(opacity),
                Err(error) => eprintln!("Warning: {error}, ignoring its opacity"),
            }
        }

        let index = self.textures.len();
        self.textures.push(ModelTexture {
            image,
            srgb: role == TextureRole::Diffuse,
        });
        self.cache.insert(key, index);
        index
    }

    fn decode(&self, source: &TextureSource) -> Result<TextureImage, String> {
        match source {
            TextureSource::File(path) => TextureImage::from_file(path)
                .map_err(|error| format!("failed to load texture {}: {error}", path.display())),
            TextureSource::Embedded(index) => {
                let texture = self
                    .scene
                    .texture(*index)
                    .ok_or_else(|| format!("embedded texture *{index} does not exist"))?;
                let data = texture.data_ref().map_err(|error| {
                    format!("failed to read embedded texture *{index}: {error}")
                })?;
                match data {
                    TextureDataRef::Compressed(bytes) => {
                        TextureImage::from_memory(bytes).map_err(|error| {
                            format!("failed to decode embedded texture *{index}: {error}")
                        })
                    }
                    TextureDataRef::Texels(texels) => Ok(TextureImage {
                        width: texture.width(),
                        height: texture.height(),
                        pixels: texels.iter().flat_map(|t| [t.r, t.g, t.b, t.a]).collect(),
                    }),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ModelData,
        tests::{SPOT, assert_valid_geometry, load, load_colored, load_with},
    };

    #[test]
    fn untextured_material_uses_defaults() {
        let model = load("spot_triangulated.obj");
        let material = &model.materials[model.batches[0].material];
        assert_eq!(
            model.textures[material.diffuse].image,
            TextureImage::default_diffuse()
        );
        assert_eq!(
            model.textures[material.normal].image,
            TextureImage::flat_normal()
        );
        assert!(model.textures[material.diffuse].srgb);
        assert!(!model.textures[material.normal].srgb);
    }

    // The shader multiplies the texture by the material's color
    #[test]
    fn untextured_materials_keep_their_color() {
        let model = ModelData::load(
            Path::new("tests/fixtures/character/character_animated.fbx"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert!(model.materials.iter().any(|m| m.base_color != [1.0; 4]));
        for material in &model.materials {
            let texture = &model.textures[material.diffuse].image;
            assert_eq!(texture.pixels, [255; 4], "{:?}", material.base_color);
        }
    }

    #[test]
    fn texture_override_applies_to_every_material() {
        let texture = Path::new(SPOT).join("spot_texture.png");
        let model = load_with(
            "spot_triangulated.obj",
            TextureOverrides {
                diffuse: Some(&texture),
                normal: None,
            },
        );
        let expected = TextureImage::from_file(&texture).unwrap();
        for material in &model.materials {
            assert_eq!(model.textures[material.diffuse].image, expected);
            assert_eq!(material.base_color, [1.0; 4]);
        }
    }

    #[test]
    fn missing_override_falls_back() {
        let model = load_with(
            "spot_triangulated.obj",
            TextureOverrides {
                diffuse: Some(Path::new("missing.png")),
                normal: Some(Path::new("missing_normal.png")),
            },
        );
        let material = &model.materials[0];
        assert_eq!(
            model.textures[material.diffuse].image,
            TextureImage::default_diffuse()
        );
        assert_eq!(
            model.textures[material.normal].image,
            TextureImage::flat_normal()
        );
    }

    #[test]
    fn gltf_materials_and_embedded_texture() {
        let model = ModelData::load(
            Path::new("tests/fixtures/gltf/alpha_modes.gltf"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert_valid_geometry(&model);
        assert!(model.has_uvs);

        let material = |name_index: usize| {
            let batch = &model.batches[name_index];
            &model.materials[batch.material]
        };
        let masked = material(0);
        let blended = material(1);

        assert_eq!(masked.alpha_mode, AlphaMode::Mask);
        assert!((masked.alpha_cutoff - 0.25).abs() < 1e-6);
        assert_eq!(masked.base_color, [1.0, 0.5, 0.25, 1.0]);
        // Assimp also derives a shininess from roughness, which sets the 0.2 floor
        assert!((masked.shininess - 68.0).abs() < 1e-3);
        assert!((masked.specular_strength - 0.2).abs() < 1e-6);

        assert_eq!(blended.alpha_mode, AlphaMode::Blend);
        assert_eq!(blended.specular_strength, 1.0);

        let opaque = material(2);
        assert_eq!(opaque.base_color[3], 0.5);
        assert_eq!(opaque.alpha_mode, AlphaMode::Opaque);

        assert_eq!(masked.diffuse, blended.diffuse);
        let texture = &model.textures[masked.diffuse].image;
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(&texture.pixels[0..4], &[255, 0, 0, 255]);
        assert!(texture.has_transparency());
    }

    #[test]
    fn mtl_transparency() {
        let model = ModelData::load(
            Path::new("tests/fixtures/obj/transparency.obj"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert_valid_geometry(&model);
        assert_eq!(model.batches.len(), 3);
        let material = |batch: usize| &model.materials[model.batches[batch].material];

        let glass = material(0);
        assert_eq!(glass.base_color, [0.0, 0.0, 1.0, 0.2]);
        assert_eq!(glass.alpha_mode, AlphaMode::Blend);

        let inverted = material(1);
        assert_eq!(inverted.base_color, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(inverted.alpha_mode, AlphaMode::Opaque);

        let cutout = material(2);
        assert_eq!(cutout.base_color, [1.0; 4]);
        assert_eq!(cutout.alpha_mode, AlphaMode::Mask);
        let texture = &model.textures[cutout.diffuse].image;
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(texture.pixels[..8], [255, 255, 255, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn unnamed_gltf_materials_keep_their_color() {
        let model = load_colored("linear.gltf", TextureOverrides::default());
        assert_eq!(model.materials[0].base_color, [0.6, 0.6, 0.6, 1.0]);
    }

    #[test]
    fn opacity_textures_blend_unless_cut_out() {
        let with_alphas = |alphas: &[u8]| TextureImage {
            width: alphas.len() as u32,
            height: 1,
            pixels: alphas.iter().flat_map(|&a| [255, 255, 255, a]).collect(),
        };
        let mode = |alphas: &[u8]| texture_alpha_mode(&with_alphas(alphas));
        assert_eq!(mode(&[255; 16]), AlphaMode::Opaque);
        assert_eq!(mode(&[0, 255, 0, 255]), AlphaMode::Mask);
        assert_eq!(mode(&[128; 16]), AlphaMode::Blend);
        assert_eq!(mode(&[0, 80, 160, 255]), AlphaMode::Blend);

        let mut edge = [255; 32];
        edge[..15].fill(0);
        edge[15] = 128;
        assert_eq!(mode(&edge), AlphaMode::Mask);
    }

    #[test]
    fn embedded_references() {
        assert_eq!(
            TextureSource::parse_embedded("*3"),
            Some(TextureSource::Embedded(3))
        );
        assert_eq!(TextureSource::parse_embedded("*x"), None);
        assert_eq!(TextureSource::parse_embedded("tex.png"), None);
        assert_eq!(
            TextureSource::from_argument(Path::new("*0")),
            TextureSource::Embedded(0)
        );
    }

    #[test]
    fn file_paths_resolve_next_to_model() {
        let dir = Path::new("models");
        assert_eq!(resolve_file_path(dir, "tex.png"), dir.join("tex.png"));
        assert_eq!(
            resolve_file_path(dir, r"C:\Users\artist\tex.png"),
            dir.join("tex.png")
        );
        assert_eq!(
            resolve_file_path(dir, "/home/artist/missing/tex.png"),
            dir.join("tex.png")
        );
        assert_eq!(
            resolve_file_path(dir, r"\\server\share\tex.png"),
            dir.join("tex.png")
        );
        let in_textures = dir.join("textures").join("tex.png");
        assert_eq!(resolve_file_path(dir, r"textures\tex.png"), in_textures);
        assert_eq!(resolve_file_path(dir, "textures/tex.png"), in_textures);
        assert_eq!(
            resolve_file_path(dir, r"..\shared\tex.png"),
            dir.join("..").join("shared").join("tex.png")
        );
    }
}
