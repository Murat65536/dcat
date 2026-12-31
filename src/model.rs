use std::{error::Error, ops::Range, path::Path};

use asset_importer::{
    AABB, Importer, Scene, mesh::Mesh, node::Node, postprocess::PostProcessSteps, raw::AiVector3D,
};
use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Mat4, Vec3};
use rayon::prelude::*;

use crate::{
    animation::{Animation, MAX_BONES, Skeleton},
    material::{
        Material, ModelTexture, TextureOverrides, VertexColors, diffuse_uv_channel, load_materials,
    },
    plain_file::PlainFile,
    texture::TextureImage,
    vertex::{Skin, Triangles, Vertex, is_flat, merge_vertices, pack_direction},
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    pub model: [[f32; 4]; 4],
    // Inverse transpose of the model matrix, for transforming normals
    pub normal: [[f32; 3]; 3],
}

impl Instance {
    const UNMOVED: Self = Self {
        model: Mat4::IDENTITY.to_cols_array_2d(),
        normal: Mat3::IDENTITY.to_cols_array_2d(),
    };
}

pub struct MeshBatch {
    pub index_range: Range<u32>,
    pub base_vertex: i32,
    pub instance_range: Range<u32>,
    pub material: usize,
}

pub struct AnimationData {
    pub skeleton: Skeleton,
    pub animations: Vec<Animation>,
}

pub struct ModelData {
    pub vertices: Vec<Vertex>,
    // One for each vertex, or none if the model is still
    pub skins: Vec<Skin>,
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
    meshes: Meshes,
    instances: Vec<Instance>,
    instance_centers: Vec<Vec3>,
    bounds: AABB,
    animation: Option<AnimationData>,
}

const POST_PROCESSING: PostProcessSteps = PostProcessSteps::TRIANGULATE
    .union(PostProcessSteps::SORT_BY_PTYPE)
    .union(PostProcessSteps::FLIP_UVS)
    .union(PostProcessSteps::GEN_BOUNDING_BOXES)
    // At most four bones per vertex, as the shader expects
    .union(PostProcessSteps::LIMIT_BONE_WEIGHTS);

impl ModelData {
    pub fn load(path: &Path, overrides: TextureOverrides) -> Result<Self, Box<dyn Error>> {
        // Normal maps need tangents, which Assimp calculates
        if overrides.normal.is_none()
            && let Some(file) = PlainFile::open(path)
            && let Some(model) = Self::load_plain(&file, path, overrides)
        {
            return Ok(model);
        }
        Self::load_with_assimp(path, overrides)
    }

    // None if Assimp has to read it after all
    pub fn load_plain(file: &PlainFile, path: &Path, overrides: TextureOverrides) -> Option<Self> {
        let (sample, extension) = file.sample()?;
        let scene = Importer::new()
            .read_from_memory_owned(sample)
            .with_memory_hint(extension)
            .with_post_process(POST_PROCESSING)
            .import()
            .ok()?;
        let model_dir = path.parent().unwrap_or(Path::new(""));
        let (materials, textures) = load_materials(&scene, model_dir, overrides);

        let triangles = file.read(materials.first()?.vertex_colors)?;
        let bounds = bounds_of(&triangles.vertices);
        let mut meshes = Meshes::default();
        let mesh = MeshData {
            triangles,
            material: 0,
            has_uvs: file.has_uvs(),
        };
        meshes.add(mesh, 0..1).ok()?;
        let geometry = Geometry {
            meshes,
            instances: vec![Instance::UNMOVED],
            instance_centers: vec![Vec3::from(bounds.center())],
            bounds,
            animation: None,
        };
        Some(Self::new(geometry, materials, textures, &scene))
    }

    pub fn load_with_assimp(
        path: &Path,
        overrides: TextureOverrides,
    ) -> Result<Self, Box<dyn Error>> {
        let scene = Importer::new()
            .import_file_with(path.as_os_str(), |b| b.with_post_process(POST_PROCESSING))?;
        let model_dir = path.parent().unwrap_or(Path::new(""));
        let (materials, textures) = load_materials(&scene, model_dir, overrides);
        let uv_channel = diffuse_uv_channel(&scene);
        let has_normal_map = materials
            .iter()
            .any(|material| textures[material.normal].image != TextureImage::flat_normal());
        let scene = if has_normal_map {
            scene.apply_postprocess(
                PostProcessSteps::GEN_NORMALS | PostProcessSteps::CALC_TANGENT_SPACE,
            )?
        } else {
            scene
        };

        let geometry = if scene.num_animations() > 0 {
            match animated_geometry(&scene, uv_channel, &materials)? {
                Some(geometry) => geometry,
                None => static_geometry(&scene, uv_channel, &materials)?,
            }
        } else {
            static_geometry(&scene, uv_channel, &materials)?
        };
        if geometry.meshes.triangles.vertices.is_empty() {
            return Err(format!("No triangle meshes found in {}", path.display()).into());
        }
        Ok(Self::new(geometry, materials, textures, &scene))
    }

    fn new(
        geometry: Geometry,
        materials: Vec<Material>,
        textures: Vec<ModelTexture>,
        scene: &Scene,
    ) -> Self {
        let coordinate_system = scene.metadata().map_or(Mat4::IDENTITY, |metadata| {
            up_axis_conversion(
                metadata.get_i32("UpAxis").unwrap_or(1),
                metadata.get_i32("UpAxisSign").unwrap_or(1),
            )
        });
        let Triangles {
            vertices,
            skins,
            indices,
        } = geometry.meshes.triangles;
        Self {
            vertices,
            skins,
            indices,
            instances: geometry.instances,
            instance_centers: geometry.instance_centers,
            batches: geometry.meshes.batches,
            materials,
            textures,
            bounds: geometry.bounds,
            coordinate_system,
            has_uvs: geometry.meshes.has_uvs,
            animation: geometry.animation,
        }
    }
}

fn bounds_of(vertices: &[Vertex]) -> AABB {
    let (min, max) = vertices
        .par_iter()
        .map(|vertex| Vec3::from(vertex.position))
        .map(|position| (position, position))
        .reduce(
            || (Vec3::INFINITY, Vec3::NEG_INFINITY),
            |a, b| (a.0.min(b.0), a.1.max(b.1)),
        );
    AABB::new(min.into(), max.into())
}

struct MeshData {
    triangles: Triangles,
    material: usize,
    has_uvs: bool,
}

impl MeshData {
    // None without triangles. The skins are for the mesh's original vertices.
    fn read(
        mesh: &Mesh,
        uv_channel: usize,
        materials: &[Material],
        skins: Vec<Skin>,
    ) -> Option<Self> {
        let indices: Vec<u32> = mesh.triangle_indices_iter().collect();
        let is_damaged = |&index: &u32| index as usize >= mesh.num_vertices();
        if indices.is_empty() || indices.iter().any(is_damaged) {
            return None;
        }

        let material = mesh.material_index().min(materials.len() - 1);
        let vertex_colors = materials[material].vertex_colors;
        let positions = mesh.vertices_raw();
        let normals = mesh.normals_raw_opt();
        let tangents = mesh.tangents_raw_opt();
        let bitangents = mesh.bitangents_raw_opt();
        let uvs = mesh.texture_coords_raw_opt(uv_channel);
        // Assimp fills in missing colors with black
        let colors = mesh
            .vertex_colors_raw_opt(0)
            .filter(|_| vertex_colors != VertexColors::Ignored)
            .filter(|colors| colors.iter().any(|c| c.r > 0.0 || c.g > 0.0 || c.b > 0.0));

        let vector = |v: &AiVector3D| Vec3::new(v.x, v.y, v.z);
        let normal = |i: usize| normals.map_or(Vec3::ZERO, |normals| vector(&normals[i]));
        let vertex = |i: usize, normal: Vec3| Vertex {
            position: vector(&positions[i]).to_array(),
            uv: uvs.map_or([0.0, 0.0], |uv| [uv[i].x, uv[i].y]),
            normal: pack_direction(normal),
            tangent: tangents.map_or(Vertex::PLAIN.tangent, |t| pack_direction(vector(&t[i]))),
            bitangent: bitangents
                .map_or(Vertex::PLAIN.bitangent, |b| pack_direction(vector(&b[i]))),
            color: colors.map_or([255; 4], |c| {
                pack_color([c[i].r, c[i].g, c[i].b, c[i].a], vertex_colors)
            }),
        };

        let triangles = if indices.len() == positions.len() {
            merge_vertices(indices.len() / 3, |range, merger| {
                for triangle in &indices.as_chunks::<3>().0[range] {
                    let corners = triangle.map(|index| index as usize);
                    let mut normals = corners.map(normal);
                    if is_flat(corners.map(|i| vector(&positions[i])), normals) {
                        normals = [Vec3::ZERO; 3];
                    }
                    for (i, normal) in corners.into_iter().zip(normals) {
                        merger.add(vertex(i, normal), skins.get(i).copied());
                    }
                }
                Some(())
            })?
        } else {
            let vertices = (0..positions.len()).into_par_iter();
            Triangles {
                vertices: vertices.map(|i| vertex(i, normal(i))).collect(),
                skins,
                indices,
            }
        };
        Some(Self {
            triangles,
            material,
            has_uvs: uvs.is_some(),
        })
    }
}

// Vertices without a bone follow their node
fn read_skins(mesh: &Mesh, skeleton: &mut Skeleton, node_index: usize) -> Vec<Skin> {
    let mut skins = vec![([0; 4], [0.0; 4]); mesh.num_vertices()];
    for bone in mesh.bones() {
        let index = skeleton.bone_index(&bone.name(), bone.offset_matrix().into());
        for weight in bone.weights_raw() {
            if let Some((bones, weights)) = skins.get_mut(weight.mVertexId as usize) {
                // Replaces the weakest if all four slots are used
                let slot = (0..4)
                    .min_by(|&a, &b| f32::total_cmp(&weights[a], &weights[b]))
                    .unwrap_or(0);
                if weight.mWeight > weights[slot] {
                    // Models with too many bones for this aren't animated
                    bones[slot] = index as u16;
                    weights[slot] = weight.mWeight;
                }
            }
        }
    }
    if skins.iter().any(|(_, weights)| *weights == [0.0; 4]) {
        let node_bone = skeleton.node_bone_index(node_index);
        for (bones, weights) in &mut skins {
            if *weights == [0.0; 4] {
                bones[0] = node_bone as u16;
                weights[0] = 1.0;
            }
        }
    }
    skins
        .into_iter()
        .map(|(bones, weights)| Skin::new(bones, weights))
        .collect()
}

// Every mesh so far, joined into one set of buffers
#[derive(Default)]
struct Meshes {
    triangles: Triangles,
    batches: Vec<MeshBatch>,
    has_uvs: bool,
}

impl Meshes {
    fn add(&mut self, mesh: MeshData, instance_range: Range<u32>) -> Result<(), Box<dyn Error>> {
        let all = &mut self.triangles;
        let first_index = u32::try_from(all.indices.len())?;
        let base_vertex = i32::try_from(all.vertices.len())?;
        if all.vertices.is_empty() {
            *all = mesh.triangles;
        } else {
            all.vertices.extend(mesh.triangles.vertices);
            all.skins.extend(mesh.triangles.skins);
            all.indices.extend(mesh.triangles.indices);
        }
        self.has_uvs |= mesh.has_uvs;
        self.batches.push(MeshBatch {
            index_range: first_index..u32::try_from(all.indices.len())?,
            base_vertex,
            instance_range,
            material: mesh.material,
        });
        Ok(())
    }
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

fn static_geometry(
    scene: &Scene,
    uv_channel: usize,
    materials: &[Material],
) -> Result<Geometry, Box<dyn Error>> {
    let mut meshes = Meshes::default();
    let mut scene_to_gpu = vec![None; scene.num_meshes()];
    for (scene_index, gpu_slot) in scene_to_gpu.iter_mut().enumerate() {
        let Some(mesh) = scene
            .mesh(scene_index)
            .and_then(|mesh| MeshData::read(&mesh, uv_channel, materials, Vec::new()))
        else {
            continue;
        };
        *gpu_slot = Some(meshes.batches.len());
        // The instances are found below
        meshes.add(mesh, 0..0)?;
    }

    let mut instance_batches = vec![Vec::<(Instance, Vec3)>::new(); meshes.batches.len()];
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
    for (batch, mesh_instances) in meshes.batches.iter_mut().zip(instance_batches) {
        let first_instance = u32::try_from(instances.len())?;
        for (instance, center) in mesh_instances {
            instances.push(instance);
            instance_centers.push(center);
        }
        batch.instance_range = first_instance..u32::try_from(instances.len())?;
    }

    Ok(Geometry {
        meshes,
        instances,
        instance_centers,
        bounds,
        animation: None,
    })
}

// None when there are more bones than the shader holds
fn animated_geometry(
    scene: &Scene,
    uv_channel: usize,
    materials: &[Material],
) -> Result<Option<Geometry>, Box<dyn Error>> {
    let Some(root) = scene.root_node() else {
        return Ok(None);
    };
    let (mut skeleton, nodes) = Skeleton::from_scene(root);
    let mut meshes = Meshes::default();
    for (node_index, node) in nodes.iter().enumerate() {
        for scene_index in node.mesh_indices_iter() {
            let Some(mesh) = scene.mesh(scene_index).filter(Mesh::has_triangles) else {
                continue;
            };
            let skins = read_skins(&mesh, &mut skeleton, node_index);
            let Some(data) = MeshData::read(&mesh, uv_channel, materials, skins) else {
                continue;
            };
            let instance = meshes.batches.len() as u32;
            meshes.add(data, instance..instance + 1)?;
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
    let mut instance_centers = Vec::with_capacity(meshes.batches.len());
    let triangles = &meshes.triangles;
    for batch in &meshes.batches {
        let mut batch_bounds = AABB::empty();
        let range =
            &triangles.indices[batch.index_range.start as usize..batch.index_range.end as usize];
        for &index in range {
            let vertex = batch.base_vertex as usize + index as usize;
            let position = triangles.vertices[vertex].position;
            let posed = triangles.skins[vertex].apply(position, &rest_pose);
            batch_bounds.expand_to_include_point(posed.into());
        }
        bounds.expand_to_include_aabb(&batch_bounds);
        instance_centers.push(Vec3::from(batch_bounds.center()));
    }

    let animations = Animation::load_all(scene, &skeleton);
    Ok(Some(Geometry {
        instances: vec![Instance::UNMOVED; meshes.batches.len()],
        instance_centers,
        meshes,
        bounds,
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

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::vertex::NO_DIRECTION;

    pub const SPOT: &str = "tests/fixtures/spot";

    pub fn load(name: &str) -> ModelData {
        load_with(name, TextureOverrides::default())
    }

    pub fn load_with(name: &str, overrides: TextureOverrides) -> ModelData {
        let path = Path::new(SPOT).join(name);
        ModelData::load(&path, overrides).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    pub fn assert_valid_geometry(model: &ModelData) {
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

        // The file has none, so its corners can be shared
        assert!(model.vertices.iter().all(|v| v.normal == NO_DIRECTION));
        assert!(model.vertices.len() < model.indices.len() / 2);
    }

    #[test]
    fn flat_normals_are_left_to_the_shader() {
        for name in ["zero_normals.stl", "flat_normals.stl"] {
            let path = Path::new("tests/fixtures/stl").join(name);
            let model = ModelData::load(&path, TextureOverrides::default()).unwrap();
            assert_valid_geometry(&model);
            assert_eq!(model.indices.len(), 4 * 3);
            assert_eq!(model.vertices.len(), 4, "{name}");
            assert!(model.vertices.iter().all(|v| v.normal == NO_DIRECTION));
        }
    }

    #[test]
    fn normal_maps_get_tangents() {
        let overrides = TextureOverrides {
            normal: Some(Path::new("tests/fixtures/spot/spot_texture.png")),
            ..Default::default()
        };
        let path = Path::new("tests/fixtures/spot/spot_triangulated.obj");
        let model = ModelData::load(path, overrides).unwrap();
        let has_tangent =
            |v: &&Vertex| ![NO_DIRECTION, pack_direction(Vec3::X)].contains(&v.tangent);
        let count = model.vertices.iter().filter(has_tangent).count();
        assert!(count > model.vertices.len() / 2, "{count} tangents");
    }

    #[test]
    fn only_flat_normals_are_dropped() {
        let corners = [Vec3::ZERO, Vec3::X, Vec3::Y];
        assert!(is_flat(corners, [Vec3::Z; 3]));
        assert!(is_flat(corners, [Vec3::Z * 0.5; 3]));
        assert!(!is_flat(corners, [Vec3::NEG_Z; 3]));
        assert!(!is_flat(corners, [Vec3::ZERO; 3]));
        // Fine meshes are almost flat
        let almost = Vec3::new(0.01, 0.0, 1.0);
        assert!(!is_flat(corners, [Vec3::Z, Vec3::Z, almost]));
    }

    #[test]
    fn missing_file_fails() {
        assert!(
            ModelData::load(Path::new("does_not_exist.obj"), TextureOverrides::default()).is_err()
        );
    }

    pub fn load_colored(name: &str, overrides: TextureOverrides) -> ModelData {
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

    fn posed<'a>(model: &'a ModelData, bones: &'a [Mat4]) -> impl Iterator<Item = Vec3> + 'a {
        let vertices = model.vertices.iter().zip(&model.skins);
        vertices.map(|(vertex, skin)| skin.apply(vertex.position, bones))
    }

    #[test]
    fn skinned_gltf_animates() {
        let model = ModelData::load(
            Path::new("tests/fixtures/gltf/skinned.gltf"),
            TextureOverrides::default(),
        )
        .unwrap();
        assert_valid_geometry(&model);
        let data = model.animation.as_ref().expect("model should be animated");
        let names: Vec<&str> = data.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["bend", "wave"]);
        assert_eq!(model.skins.len(), model.vertices.len());

        let pose = |animation: Option<usize>| {
            let mut bones = Vec::new();
            let animation = animation.map(|i| (&data.animations[i], data.animations[i].duration()));
            data.skeleton.pose(animation, &mut bones);
            bones
        };
        let rest = pose(None);
        let vertex_at = |position: Vec3| {
            posed(&model, &rest)
                .position(|vertex| vertex.abs_diff_eq(position, 1e-4))
                .unwrap_or_else(|| panic!("no vertex at {position} in the rest pose"))
        };
        let bar_top = vertex_at(Vec3::new(0.1, 2.0, 0.0));
        let bar_middle = vertex_at(Vec3::new(0.1, 1.0, 0.0));
        let flag_corner = vertex_at(Vec3::new(2.2, 0.2, 0.0));

        // The elbow has turned 90 degrees about Z and the flag has risen by one
        let bend = pose(Some(0));
        let check = |vertex: usize, bones: &[Mat4], expected: Vec3| {
            let actual = posed(&model, bones).nth(vertex).unwrap();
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
        for (start, end) in posed(&model, &rest).zip(posed(&model, &end)) {
            let moved = end - start;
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
        assert_eq!(model.skins.len(), model.vertices.len());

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
        let moved = posed(&model, &rest)
            .zip(posed(&model, &walking))
            .filter(|(rest, walking)| rest.distance(*walking) > height * 0.01)
            .count();
        assert!(
            moved > model.vertices.len() / 10,
            "{moved} of {} moved",
            model.vertices.len()
        );
    }

    #[test]
    fn static_models_have_no_animation() {
        let model = load("spot_triangulated.obj");
        assert!(model.animation.is_none());
        assert!(model.skins.is_empty());
    }

    #[test]
    fn up_axis_with_sign() {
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
