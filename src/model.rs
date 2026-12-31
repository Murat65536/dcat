use std::{
    collections::HashMap,
    error::Error,
    ops::Range,
    path::{Path, PathBuf},
};

use asset_importer::{
    AABB, Importer, Scene,
    material::{Material as SceneMaterial, TextureType},
    mesh::Mesh,
    node::Node,
    postprocess::PostProcessSteps,
    texture::TextureDataRef,
};
use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Mat4, Vec3};
use typed_path::{Utf8Component, Utf8WindowsPath};

use crate::{
    animation::{Animation, MAX_BONES, Skeleton},
    texture::TextureImage,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
    pub normal: [f32; 3],
    pub tangent: [f32; 3],
    pub bitangent: [f32; 3],
    pub bone_ids: [u32; 4],
    pub bone_weights: [f32; 4],
    // In sRGB, with a linear alpha
    pub color: [u8; 4],
}

impl Vertex {
    pub fn skinned_position(&self, bones: &[Mat4]) -> Vec3 {
        let skin: Mat4 = self
            .bone_ids
            .iter()
            .zip(self.bone_weights)
            .filter(|&(_, weight)| weight > 0.0)
            .map(|(&id, weight)| bones.get(id as usize).copied().unwrap_or(Mat4::IDENTITY) * weight)
            .fold(Mat4::ZERO, |sum, matrix| sum + matrix);
        skin.transform_point3(Vec3::from(self.position))
    }

    // Replaces the weakest if all four slots are used
    fn add_bone(&mut self, bone: usize, weight: f32) {
        let slot = (0..4)
            .min_by(|&a, &b| self.bone_weights[a].total_cmp(&self.bone_weights[b]))
            .unwrap_or(0);
        if weight > self.bone_weights[slot] {
            self.bone_ids[slot] = bone as u32;
            self.bone_weights[slot] = weight;
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    pub model: [[f32; 4]; 4],
    // Inverse transpose of the model matrix, for transforming normals
    pub normal: [[f32; 3]; 3],
}

pub struct MeshBatch {
    pub index_range: Range<u32>,
    pub base_vertex: i32,
    pub instance_range: Range<u32>,
    pub material: usize,
}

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

pub struct AnimationData {
    pub skeleton: Skeleton,
    pub animations: Vec<Animation>,
}

pub struct ModelData {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub instances: Vec<Instance>,
    // In model space, for sorting blended draws
    pub instance_centers: Vec<Vec3>,
    pub batches: Vec<MeshBatch>,
    pub materials: Vec<Material>,
    pub textures: Vec<ModelTexture>,
    pub bounds: AABB,
    // Rotates the file's up axis to +Y
    pub coordinate_system: Mat4,
    // Otherwise textures are projected
    pub has_uvs: bool,
    pub animation: Option<AnimationData>,
}

struct Geometry {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    instances: Vec<Instance>,
    instance_centers: Vec<Vec3>,
    batches: Vec<MeshBatch>,
    bounds: AABB,
    has_uvs: bool,
    animation: Option<AnimationData>,
}

impl ModelData {
    pub fn load(path: &Path, overrides: TextureOverrides) -> Result<Self, Box<dyn Error>> {
        let scene = Importer::new().import_file_with(path.as_os_str(), |b| {
            b.with_post_process(
                PostProcessSteps::TRIANGULATE
                    | PostProcessSteps::GEN_NORMALS
                    | PostProcessSteps::CALC_TANGENT_SPACE
                    | PostProcessSteps::JOIN_IDENTICAL_VERTICES
                    | PostProcessSteps::SORT_BY_PTYPE
                    | PostProcessSteps::FLIP_UVS
                    | PostProcessSteps::GEN_BOUNDING_BOXES
                    // At most four bones per vertex, as the shader expects
                    | PostProcessSteps::LIMIT_BONE_WEIGHTS,
            )
        })?;

        let model_dir = path.parent().unwrap_or(Path::new(""));
        let mut textures = TextureLoader::new(&scene);
        let materials = load_materials(&scene, model_dir, overrides, &mut textures);
        let uv_channel = diffuse_uv_channel(&scene);

        let geometry = if scene.num_animations() > 0 {
            match animated_geometry(&scene, uv_channel, &materials)? {
                Some(geometry) => geometry,
                None => static_geometry(&scene, uv_channel, &materials)?,
            }
        } else {
            static_geometry(&scene, uv_channel, &materials)?
        };
        if geometry.vertices.is_empty() {
            return Err(format!("No triangle meshes found in {}", path.display()).into());
        }

        let coordinate_system = scene.metadata().map_or(Mat4::IDENTITY, |metadata| {
            up_axis_conversion(
                metadata.get_i32("UpAxis").unwrap_or(1),
                metadata.get_i32("UpAxisSign").unwrap_or(1),
            )
        });

        Ok(Self {
            vertices: geometry.vertices,
            indices: geometry.indices,
            instances: geometry.instances,
            instance_centers: geometry.instance_centers,
            batches: geometry.batches,
            materials,
            textures: textures.finish(),
            bounds: geometry.bounds,
            coordinate_system,
            has_uvs: geometry.has_uvs,
            animation: geometry.animation,
        })
    }
}

// None for points and lines
fn mesh_vertices(
    mesh: &Mesh,
    uv_channel: usize,
    vertex_colors: VertexColors,
) -> Option<(Vec<Vertex>, Vec<u32>, bool)> {
    if !mesh.has_vertices() || !mesh.has_triangles() {
        return None;
    }
    let indices: Vec<u32> = mesh.triangle_indices_iter().collect();
    if indices.is_empty() {
        return None;
    }

    let normals = mesh.normals_raw_opt();
    let tangents = mesh.tangents_raw_opt().zip(mesh.bitangents_raw_opt());
    let uvs = mesh.texture_coords_raw_opt(uv_channel);
    // Assimp fills in missing colors with black
    let colors = mesh
        .vertex_colors_raw_opt(0)
        .filter(|_| vertex_colors != VertexColors::Ignored)
        .filter(|colors| colors.iter().any(|c| c.r > 0.0 || c.g > 0.0 || c.b > 0.0));
    let vertices = mesh
        .vertices_raw()
        .iter()
        .enumerate()
        .map(|(i, position)| {
            let (tangent, bitangent) = tangents
                .map_or(([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]), |(t, b)| {
                    ([t[i].x, t[i].y, t[i].z], [b[i].x, b[i].y, b[i].z])
                });
            Vertex {
                position: [position.x, position.y, position.z],
                uv: uvs.map_or([0.0, 0.0], |uv| [uv[i].x, uv[i].y]),
                normal: normals.map_or([0.0, 1.0, 0.0], |n| [n[i].x, n[i].y, n[i].z]),
                tangent,
                bitangent,
                bone_ids: [0; 4],
                bone_weights: [0.0; 4],
                color: colors.map_or([255; 4], |c| {
                    pack_color([c[i].r, c[i].g, c[i].b, c[i].a], vertex_colors)
                }),
            }
        })
        .collect();
    Some((vertices, indices, uvs.is_some()))
}

fn pack_color([r, g, b, a]: [f32; 4], vertex_colors: VertexColors) -> [u8; 4] {
    let to_srgb = |value: f32| {
        if vertex_colors != VertexColors::Linear {
            value
        } else if value <= 0.0031308 {
            value * 12.92
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        }
    };
    [to_srgb(r), to_srgb(g), to_srgb(b), a].map(|value| (value * 255.0).round() as u8)
}

// Some exporters write zeros for normals, mostly in STLs. Assimp's
// FIND_INVALID_DATA would drop the whole mesh's normals over a single bad one.
fn repair_normals(vertices: &mut Vec<Vertex>, indices: &mut [u32]) {
    let usable = |normal: [f32; 3]| Vec3::from(normal).try_normalize().is_some();
    let broken: Vec<bool> = vertices.iter().map(|v| !usable(v.normal)).collect();
    if !broken.contains(&true) {
        return;
    }

    for triangle in indices.as_chunks_mut::<3>().0 {
        if !triangle.iter().any(|&index| broken[index as usize]) {
            continue;
        }
        let [a, b, c] = triangle.map(|index| Vec3::from(vertices[index as usize].position));
        // A triangle without an area isn't visible, so any direction will do
        let normal = (b - a).cross(c - a).normalize_or(Vec3::Y).to_array();
        for index in triangle {
            let vertex = &mut vertices[*index as usize];
            if !broken[*index as usize] || vertex.normal == normal {
                continue;
            }
            if usable(vertex.normal) {
                // Already repaired for a triangle facing another way
                let copy = Vertex { normal, ..*vertex };
                *index = vertices.len() as u32;
                vertices.push(copy);
            } else {
                vertex.normal = normal;
            }
        }
    }
}

fn static_geometry(
    scene: &Scene,
    uv_channel: usize,
    materials: &[Material],
) -> Result<Geometry, Box<dyn Error>> {
    let mut vertices = Vec::<Vertex>::new();
    let mut indices = Vec::<u32>::new();
    let mut batches = Vec::<MeshBatch>::new();
    let mut scene_to_gpu = vec![None; scene.num_meshes()];
    let mut has_uvs = false;

    for (scene_index, gpu_slot) in scene_to_gpu.iter_mut().enumerate() {
        let Some(mesh) = scene.mesh(scene_index) else {
            continue;
        };
        let material = mesh.material_index().min(materials.len() - 1);
        let Some((mut mesh_vertices, mut mesh_indices, mesh_has_uvs)) =
            mesh_vertices(&mesh, uv_channel, materials[material].vertex_colors)
        else {
            continue;
        };
        has_uvs |= mesh_has_uvs;
        repair_normals(&mut mesh_vertices, &mut mesh_indices);

        let first_index = u32::try_from(indices.len())?;
        let base_vertex = i32::try_from(vertices.len())?;
        vertices.extend(mesh_vertices);
        indices.extend(mesh_indices);

        *gpu_slot = Some(batches.len());
        batches.push(MeshBatch {
            index_range: first_index..u32::try_from(indices.len())?,
            base_vertex,
            instance_range: 0..0,
            material,
        });
    }

    let mut instance_batches = vec![Vec::<(Instance, Vec3)>::new(); batches.len()];
    let mut bounds = AABB::empty();
    if let Some(root) = scene.root_node() {
        visit_node(
            scene,
            &root,
            Mat4::IDENTITY,
            &scene_to_gpu,
            &mut instance_batches,
            &mut bounds,
        );
    }

    let instance_count = instance_batches.iter().map(Vec::len).sum();
    let mut instances = Vec::with_capacity(instance_count);
    let mut instance_centers = Vec::with_capacity(instance_count);
    for (batch, mesh_instances) in batches.iter_mut().zip(instance_batches) {
        let first_instance = u32::try_from(instances.len())?;
        for (instance, center) in mesh_instances {
            instances.push(instance);
            instance_centers.push(center);
        }
        batch.instance_range = first_instance..u32::try_from(instances.len())?;
    }

    Ok(Geometry {
        vertices,
        indices,
        instances,
        instance_centers,
        batches,
        bounds,
        has_uvs,
        animation: None,
    })
}

// Vertices without a bone follow their node. None when there are more bones
// than the shader holds.
fn animated_geometry(
    scene: &Scene,
    uv_channel: usize,
    materials: &[Material],
) -> Result<Option<Geometry>, Box<dyn Error>> {
    let Some(root) = scene.root_node() else {
        return Ok(None);
    };
    let (mut skeleton, nodes) = Skeleton::from_scene(root);
    let mut vertices = Vec::<Vertex>::new();
    let mut indices = Vec::<u32>::new();
    let mut batches = Vec::<MeshBatch>::new();
    let mut has_uvs = false;

    for (node_index, node) in nodes.iter().enumerate() {
        for scene_index in node.mesh_indices_iter() {
            let Some(mesh) = scene.mesh(scene_index) else {
                continue;
            };
            let material = mesh.material_index().min(materials.len() - 1);
            let Some((mut mesh_vertices, mut mesh_indices, mesh_has_uvs)) =
                mesh_vertices(&mesh, uv_channel, materials[material].vertex_colors)
            else {
                continue;
            };
            has_uvs |= mesh_has_uvs;

            for bone in mesh.bones() {
                let index = skeleton.bone_index(&bone.name(), bone.offset_matrix().into());
                for weight in bone.weights_raw() {
                    if let Some(vertex) = mesh_vertices.get_mut(weight.mVertexId as usize) {
                        vertex.add_bone(index, weight.mWeight);
                    }
                }
            }
            if mesh_vertices.iter().any(|v| v.bone_weights == [0.0; 4]) {
                let node_bone = skeleton.node_bone_index(node_index);
                for vertex in &mut mesh_vertices {
                    if vertex.bone_weights == [0.0; 4] {
                        vertex.add_bone(node_bone, 1.0);
                    }
                }
            }
            for vertex in &mut mesh_vertices {
                let total: f32 = vertex.bone_weights.iter().sum();
                vertex.bone_weights = vertex.bone_weights.map(|w| w / total);
            }
            // After the bones, which refer to vertices by their original index
            repair_normals(&mut mesh_vertices, &mut mesh_indices);

            let first_index = u32::try_from(indices.len())?;
            let base_vertex = i32::try_from(vertices.len())?;
            vertices.extend(mesh_vertices);
            indices.extend(mesh_indices);
            batches.push(MeshBatch {
                index_range: first_index..u32::try_from(indices.len())?,
                base_vertex,
                instance_range: batches.len() as u32..batches.len() as u32 + 1,
                material,
            });
        }
    }

    if skeleton.bone_count() > MAX_BONES {
        eprintln!(
            "Warning: model uses {} bones but at most {MAX_BONES} are supported; \
             animations are disabled",
            skeleton.bone_count()
        );
        return Ok(None);
    }

    let mut rest_pose = Vec::new();
    skeleton.pose(None, &mut rest_pose);
    let mut bounds = AABB::empty();
    let mut instance_centers = Vec::with_capacity(batches.len());
    for batch in &batches {
        let mut batch_bounds = AABB::empty();
        let range = &indices[batch.index_range.start as usize..batch.index_range.end as usize];
        for &index in range {
            let vertex = &vertices[batch.base_vertex as usize + index as usize];
            batch_bounds.expand_to_include_point(vertex.skinned_position(&rest_pose).into());
        }
        bounds.expand_to_include_aabb(&batch_bounds);
        instance_centers.push(Vec3::from(batch_bounds.center()));
    }

    let identity = Instance {
        model: Mat4::IDENTITY.to_cols_array_2d(),
        normal: Mat3::IDENTITY.to_cols_array_2d(),
    };
    let animations = Animation::load_all(scene, &skeleton);
    Ok(Some(Geometry {
        instances: vec![identity; batches.len()],
        instance_centers,
        vertices,
        indices,
        batches,
        bounds,
        has_uvs,
        animation: Some(AnimationData {
            skeleton,
            animations,
        }),
    }))
}

fn visit_node(
    scene: &Scene,
    node: &Node,
    parent_world: Mat4,
    scene_to_gpu: &[Option<usize>],
    instance_batches: &mut [Vec<(Instance, Vec3)>],
    bounds: &mut AABB,
) {
    let local: Mat4 = node.transformation().into();
    let world = parent_world * local;

    let normal_matrix = Mat3::from_mat4(world).inverse().transpose();
    // A degenerate transform has no inverse; its normals are meaningless anyway
    let normal_matrix = if normal_matrix.is_finite() {
        normal_matrix
    } else {
        Mat3::from_mat4(world)
    };

    for scene_index in node.mesh_indices_iter() {
        let Some(gpu_index) = scene_to_gpu.get(scene_index).copied().flatten() else {
            continue;
        };

        let Some(mesh) = scene.mesh(scene_index) else {
            continue;
        };
        let world_bounds = mesh.aabb().transformed(&world.into());
        bounds.expand_to_include_aabb(&world_bounds);

        instance_batches[gpu_index].push((
            Instance {
                model: world.to_cols_array_2d(),
                normal: normal_matrix.to_cols_array_2d(),
            },
            Vec3::from(world_bounds.center()),
        ));
    }

    for child in node.children() {
        visit_node(scene, &child, world, scene_to_gpu, instance_batches, bounds);
    }
}

// Assimp's axes: 0 = X, 1 = Y, 2 = Z
fn up_axis_conversion(axis: i32, sign: i32) -> Mat4 {
    let sign = if sign < 0 { -1.0 } else { 1.0 };
    let quarter_turn = 90f32.to_radians();
    match axis {
        0 => Mat4::from_rotation_z(sign * quarter_turn),
        2 => Mat4::from_rotation_x(-sign * quarter_turn),
        _ if sign < 0.0 => Mat4::from_rotation_x(std::f32::consts::PI),
        _ => Mat4::IDENTITY,
    }
}

fn diffuse_uv_channel(scene: &Scene) -> usize {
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

fn load_materials(
    scene: &Scene,
    model_dir: &Path,
    overrides: TextureOverrides,
    textures: &mut TextureLoader,
) -> Vec<Material> {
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
    materials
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

    fn finish(self) -> Vec<ModelTexture> {
        self.textures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPOT: &str = "tests/fixtures/spot";

    fn load(name: &str) -> ModelData {
        load_with(name, TextureOverrides::default())
    }

    fn load_with(name: &str, overrides: TextureOverrides) -> ModelData {
        let path = Path::new(SPOT).join(name);
        ModelData::load(&path, overrides).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn assert_valid_geometry(model: &ModelData) {
        assert!(!model.vertices.is_empty());
        assert!(!model.indices.is_empty());
        assert_eq!(model.indices.len() % 3, 0);
        assert!(!model.batches.is_empty());
        assert!(!model.instances.is_empty());

        for batch in &model.batches {
            for &index in
                &model.indices[batch.index_range.start as usize..batch.index_range.end as usize]
            {
                let vertex = batch.base_vertex as usize + index as usize;
                assert!(vertex < model.vertices.len());
            }
            assert!(batch.material < model.materials.len());
        }
        for material in &model.materials {
            assert!(material.diffuse < model.textures.len());
            assert!(material.normal < model.textures.len());
        }
    }

    #[test]
    fn triangulated_geometry() {
        let model = load("spot_triangulated.obj");
        assert_valid_geometry(&model);
        assert!(model.has_uvs);
        assert!(!model.bounds.is_empty());

        for vertex in &model.vertices {
            let length = glam::Vec3::from(vertex.normal).length();
            assert!((length - 1.0).abs() < 1e-3, "normal length {length}");
        }
    }

    #[test]
    fn zeroed_normals_are_replaced() {
        use glam::Vec3;
        let model = ModelData::load(
            Path::new("tests/fixtures/stl/zero_normals.stl"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert_valid_geometry(&model);
        assert_eq!(model.indices.len(), 4 * 3);

        let inside = Vec3::splat(0.25);
        for triangle in model.indices.as_chunks::<3>().0 {
            let corners = triangle.map(|index| &model.vertices[index as usize]);
            let [a, b, c] = corners.map(|vertex| Vec3::from(vertex.position));
            let expected = (b - a).cross(c - a).normalize();
            assert!(expected.dot(a - inside) > 0.0);
            for vertex in corners {
                let normal = Vec3::from(vertex.normal);
                assert!(normal.abs_diff_eq(expected, 1e-6), "{normal} != {expected}");
            }
        }
    }

    #[test]
    fn only_broken_normals_are_replaced() {
        let vertex = |position, normal| Vertex {
            position,
            normal,
            uv: [0.5, 0.25],
            tangent: [1.0, 0.0, 0.0],
            bitangent: [0.0, 0.0, 1.0],
            bone_ids: [7, 0, 0, 0],
            bone_weights: [1.0, 0.0, 0.0, 0.0],
            color: [10, 20, 30, 255],
        };
        let smooth = [0.6, 0.0, 0.8];
        // Two triangles sharing an edge, and one without an area
        let mut vertices = vec![
            vertex([0.0, 0.0, 0.0], [0.0; 3]),
            vertex([0.0, 1.0, 0.0], smooth),
            vertex([-1.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0]),
            vertex([0.0, 0.0, -1.0], smooth),
            vertex([5.0, 5.0, 5.0], [0.0; 3]),
        ];
        let mut indices = vec![0, 1, 2, 0, 3, 1, 4, 4, 4];
        repair_normals(&mut vertices, &mut indices);

        let normals: Vec<_> = indices
            .iter()
            .map(|&index| vertices[index as usize].normal)
            .collect();
        let (x, y, z) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        assert_eq!(normals, [z, smooth, z, x, smooth, smooth, y, y, y]);
        assert_eq!(vertices.len(), 6);
        assert_eq!(indices, [0, 1, 2, 5, 3, 1, 4, 4, 4]);
        assert_eq!(vertices[5].position, vertices[0].position);
        assert_eq!(vertices[5].uv, vertices[0].uv);
        assert_eq!(vertices[5].bone_ids, vertices[0].bone_ids);
        assert_eq!(vertices[5].color, vertices[0].color);
    }

    #[test]
    fn missing_file_fails() {
        assert!(
            ModelData::load(Path::new("does_not_exist.obj"), TextureOverrides::default()).is_err()
        );
    }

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

    fn load_colored(name: &str, overrides: TextureOverrides) -> ModelData {
        let path = Path::new("tests/fixtures/colored").join(name);
        ModelData::load(&path, overrides).unwrap()
    }

    #[test]
    fn vertex_colors_are_kept() {
        let model = load_colored("cube.ply", TextureOverrides::default());
        assert_eq!(model.materials[0].base_color, [1.0; 4]);
        for vertex in &model.vertices {
            let [r, g, b] = vertex.position.map(|p| if p > 0.0 { 230 } else { 60 });
            assert_eq!(vertex.color, [r, g, b, 255]);
        }
    }

    #[test]
    fn gltf_vertex_colors_are_linear() {
        let model = load_colored("linear.gltf", TextureOverrides::default());
        let mut colors: Vec<_> = model.vertices.iter().map(|v| v.color).collect();
        colors.sort();
        assert_eq!(
            colors,
            [[0, 0, 0, 255], [188, 188, 188, 128], [255, 137, 13, 255]]
        );
    }

    #[test]
    fn unnamed_gltf_materials_keep_their_color() {
        let model = load_colored("linear.gltf", TextureOverrides::default());
        assert_eq!(model.materials[0].base_color, [0.6, 0.6, 0.6, 1.0]);
    }

    #[test]
    fn missing_vertex_colors_are_not_black() {
        let model = load_colored("partly.obj", TextureOverrides::default());
        assert_eq!(model.materials[0].base_color, [1.0; 4]);
        let colors = |batch: usize| {
            let start = model.batches[batch].base_vertex as usize;
            model.vertices[start..start + 3].iter().map(|v| v.color)
        };
        assert!(colors(0).eq([[255, 128, 0, 255]; 3]));
        assert!(colors(1).eq([[255; 4]; 3]));
    }

    #[test]
    fn textures_replace_vertex_colors_except_in_gltf() {
        let overrides = TextureOverrides {
            diffuse: Some(Path::new("tests/fixtures/obj/opacity.png")),
            normal: None,
        };
        let is_white = |vertex: &Vertex| vertex.color == [255; 4];
        let ply = load_colored("cube.ply", overrides);
        assert!(ply.vertices.iter().all(is_white));
        let gltf = load_colored("linear.gltf", overrides);
        assert!(!gltf.vertices.iter().any(is_white));

        let missing = TextureOverrides {
            diffuse: Some(Path::new("missing.png")),
            normal: None,
        };
        let ply = load_colored("cube.ply", missing);
        assert!(!ply.vertices.iter().all(is_white));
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
    fn skinned_gltf_animates() {
        use glam::Vec3;
        let model = ModelData::load(
            Path::new("tests/fixtures/gltf/skinned.gltf"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert_valid_geometry(&model);
        let data = model.animation.as_ref().expect("model should be animated");
        let names: Vec<&str> = data.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["bend", "wave"]);
        for vertex in &model.vertices {
            let total: f32 = vertex.bone_weights.iter().sum();
            assert!((total - 1.0).abs() < 1e-5, "{:?}", vertex.bone_weights);
        }

        let pose = |animation: Option<usize>| {
            let mut bones = Vec::new();
            let animation = animation.map(|i| (&data.animations[i], data.animations[i].duration()));
            data.skeleton.pose(animation, &mut bones);
            bones
        };
        let rest = pose(None);
        let vertex_at = |position: Vec3| {
            model
                .vertices
                .iter()
                .find(|v| v.skinned_position(&rest).abs_diff_eq(position, 1e-4))
                .unwrap_or_else(|| panic!("no vertex at {position} in the rest pose"))
        };
        let bar_top = vertex_at(Vec3::new(0.1, 2.0, 0.0));
        let bar_middle = vertex_at(Vec3::new(0.1, 1.0, 0.0));
        let flag_corner = vertex_at(Vec3::new(2.2, 0.2, 0.0));

        // The elbow has turned 90 degrees about Z and the flag has risen by one
        let bend = pose(Some(0));
        let check = |vertex: &Vertex, bones: &[Mat4], expected: Vec3| {
            let actual = vertex.skinned_position(bones);
            assert!(actual.abs_diff_eq(expected, 1e-4), "{actual} != {expected}");
        };
        check(bar_top, &bend, Vec3::new(-1.0, 1.1, 0.0));
        check(bar_middle, &bend, Vec3::new(0.05, 1.05, 0.0));
        check(flag_corner, &bend, Vec3::new(2.2, 1.2, 0.0));
        check(bar_top, &pose(Some(1)), Vec3::new(1.0, 0.9, 0.0));

        let min = Vec3::from(model.bounds.min);
        let max = Vec3::from(model.bounds.max);
        assert!(min.abs_diff_eq(Vec3::new(-0.1, -0.2, 0.0), 1e-4), "{min}");
        assert!(max.abs_diff_eq(Vec3::new(2.2, 2.0, 0.0), 1e-4), "{max}");
    }

    // Two parts 0.8 wide, centered at x = -1 and x = 1, that rise by one
    fn assert_two_parts_apart(name: &str) {
        use glam::Vec3;
        let path = Path::new("tests/fixtures/gltf").join(name);
        let model = ModelData::load(&path, TextureOverrides::default()).unwrap();
        assert_valid_geometry(&model);
        let min = Vec3::from(model.bounds.min);
        let max = Vec3::from(model.bounds.max);
        assert!(min.abs_diff_eq(Vec3::new(-1.4, -0.4, 0.0), 1e-4), "{min}");
        assert!(max.abs_diff_eq(Vec3::new(1.4, 0.4, 0.0), 1e-4), "{max}");

        let data = model.animation.as_ref().expect("model should be animated");
        let animation = &data.animations[0];
        let (mut rest, mut end) = (Vec::new(), Vec::new());
        data.skeleton.pose(None, &mut rest);
        data.skeleton
            .pose(Some((animation, animation.duration())), &mut end);
        for vertex in &model.vertices {
            let moved = vertex.skinned_position(&end) - vertex.skinned_position(&rest);
            assert!(moved.abs_diff_eq(Vec3::Y, 1e-4), "{moved}");
        }
    }

    #[test]
    fn skins_sharing_a_joint_keep_their_own_binding() {
        assert_two_parts_apart("shared_joint.gltf");
    }

    #[test]
    fn nodes_with_the_same_name_stay_apart() {
        assert_two_parts_apart("duplicate_names.gltf");
    }

    // A real-world rigged FBX (Quaternius, CC0)
    #[test]
    fn rigged_fbx_character_animates() {
        use glam::Vec3;
        let model = ModelData::load(
            Path::new("tests/fixtures/character/character_animated.fbx"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert_valid_geometry(&model);
        let data = model.animation.as_ref().expect("model should be animated");
        let names: Vec<&str> = data.animations.iter().map(|a| a.name.as_str()).collect();
        assert!(names.len() >= 13, "{names:?}");
        for expected in ["Idle", "Walk", "Run"] {
            assert!(names.contains(&expected), "no {expected} in {names:?}");
        }
        // Its meshes share one set of bones, with offsets that differ by rounding
        let bone_count = data.skeleton.bone_count();
        assert!(bone_count < 40, "{bone_count} bones");
        for vertex in &model.vertices {
            let total: f32 = vertex.bone_weights.iter().sum();
            assert!((total - 1.0).abs() < 1e-4, "{:?}", vertex.bone_weights);
        }

        let size = model
            .coordinate_system
            .transform_vector3(Vec3::from(model.bounds.max) - Vec3::from(model.bounds.min))
            .abs();
        assert!(size.y > size.x && size.y > size.z, "{size}");

        let walk = data.animations.iter().find(|a| a.name == "Walk").unwrap();
        let (mut rest, mut walking) = (Vec::new(), Vec::new());
        data.skeleton.pose(None, &mut rest);
        data.skeleton
            .pose(Some((walk, walk.duration() / 4.0)), &mut walking);
        let height = size.y;
        let moved = model
            .vertices
            .iter()
            .filter(|v| {
                v.skinned_position(&rest)
                    .distance(v.skinned_position(&walking))
                    > height * 0.01
            })
            .count();
        assert!(
            moved > model.vertices.len() / 10,
            "{moved} of {} moved",
            model.vertices.len()
        );
    }

    #[test]
    fn static_models_have_no_animation() {
        assert!(load("spot_triangulated.obj").animation.is_none());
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

    #[test]
    fn up_axis_with_sign() {
        use glam::Vec3;
        for (axis, sign, declared_up) in [
            (0, 1, Vec3::X),
            (0, -1, Vec3::NEG_X),
            (1, 1, Vec3::Y),
            (1, -1, Vec3::NEG_Y),
            (2, 1, Vec3::Z),
            (2, -1, Vec3::NEG_Z),
        ] {
            let up = up_axis_conversion(axis, sign).transform_vector3(declared_up);
            assert!(
                up.abs_diff_eq(Vec3::Y, 1e-6),
                "axis {axis} sign {sign}: {up}"
            );
        }
    }

    #[test]
    fn up_axis() {
        let z_up = up_axis_conversion(2, 1);
        assert!(
            z_up.transform_vector3(glam::Vec3::Z)
                .abs_diff_eq(glam::Vec3::Y, 1e-6)
        );
        let x_up = up_axis_conversion(0, 1);
        assert!(
            x_up.transform_vector3(glam::Vec3::X)
                .abs_diff_eq(glam::Vec3::Y, 1e-6)
        );
        assert_eq!(up_axis_conversion(1, 1), Mat4::IDENTITY);
    }
}
