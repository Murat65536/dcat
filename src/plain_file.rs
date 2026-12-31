// Reads plain STL and PLY files, as Assimp takes seconds for millions of
// triangles. Anything out of the ordinary is left to Assimp.

use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
};

use bytemuck::Zeroable;
use glam::Vec3;
use rayon::prelude::*;

use crate::{
    material::VertexColors,
    vertex::{NO_DIRECTION, Triangles, Vertex, is_flat, merge_vertices, pack_direction},
};

const STL_HEADER: usize = 84;
const MAX_PLY_HEADER: u64 = 64 << 10;
// Enough to be worth a thread
const CHUNK: usize = 1 << 15;

pub enum PlainFile {
    Stl(Stl),
    Ply(Ply),
}

pub struct Stl {
    header: [u8; STL_HEADER],
    triangles: Records,
}

pub struct Ply {
    header: String,
    vertices: Records,
    faces: Records,
    layout: PlyLayout,
}

// Where each value is within a record
#[derive(Clone, Debug, Default, PartialEq)]
struct PlyLayout {
    position: [Option<(usize, Float)>; 3],
    normal: [Option<(usize, Float)>; 3],
    uv: [Option<(usize, Float)>; 2],
    color: [Option<usize>; 4],
    // The byte with the number of corners, before the corners themselves
    corners: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Float {
    Single,
    Double,
}

impl Float {
    fn read(self, record: &[u8], offset: usize) -> f32 {
        match self {
            Self::Single => f32::from_le_bytes(bytes(record, offset)),
            Self::Double => f64::from_le_bytes(bytes(record, offset)) as f32,
        }
    }
}

fn bytes<const N: usize>(record: &[u8], offset: usize) -> [u8; N] {
    record[offset..offset + N].try_into().unwrap()
}

// Values of the same size, one after another
struct Records {
    path: PathBuf,
    start: u64,
    size: usize,
    count: usize,
}

impl Records {
    fn read(&self, range: Range<usize>) -> Option<Vec<u8>> {
        let mut file = File::open(&self.path).ok()?;
        let start = self.start + range.start as u64 * self.size as u64;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut records = vec![0; range.len() * self.size];
        file.read_exact(&mut records).ok()?;
        Some(records)
    }

    fn end(&self) -> Option<u64> {
        (self.count as u64)
            .checked_mul(self.size as u64)?
            .checked_add(self.start)
    }

    // Turns each record into `width` values
    fn convert<T: Zeroable + Copy + Send>(
        &self,
        width: usize,
        convert: impl Fn(&[u8], &mut [T]) -> Option<()> + Sync,
    ) -> Option<Vec<T>> {
        let mut values = vec![T::zeroed(); self.count * width];
        values
            .par_chunks_mut(CHUNK * width)
            .enumerate()
            .try_for_each(|(chunk, values)| {
                let first = chunk * CHUNK;
                let records = self.read(first..first + values.len() / width)?;
                records
                    .chunks_exact(self.size)
                    .zip(values.chunks_exact_mut(width))
                    .try_for_each(|(record, values)| convert(record, values))
            })?;
        Some(values)
    }
}

impl PlainFile {
    pub fn open(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_lowercase();
        let metadata = path.metadata().ok().filter(|metadata| metadata.is_file())?;
        match extension.as_str() {
            "stl" => Stl::open(path, metadata.len()).map(Self::Stl),
            "ply" => Ply::open(path, metadata.len()).map(Self::Ply),
            _ => None,
        }
    }

    // The same file with a single triangle, for Assimp to read the material from
    pub fn sample(&self) -> Option<(Vec<u8>, &'static str)> {
        match self {
            Self::Stl(stl) => Some((stl.sample()?, "stl")),
            Self::Ply(ply) => Some((ply.sample()?, "ply")),
        }
    }

    pub fn has_uvs(&self) -> bool {
        matches!(self, Self::Ply(ply) if ply.layout.uv[0].is_some())
    }

    pub fn read(&self, vertex_colors: VertexColors) -> Option<Triangles> {
        match self {
            Self::Stl(stl) => stl.read(),
            Self::Ply(ply) => ply.read(vertex_colors),
        }
    }
}

impl Stl {
    fn open(path: &Path, file_size: u64) -> Option<Self> {
        let mut header = [0; STL_HEADER];
        File::open(path).ok()?.read_exact(&mut header).ok()?;
        // Only some programs write colors, and not all in the same way
        if header.windows(6).any(|window| window == b"COLOR=") {
            return None;
        }
        let triangles = Records {
            path: path.to_path_buf(),
            start: STL_HEADER as u64,
            size: 50,
            count: u32::from_le_bytes(bytes(&header, 80)) as usize,
        };
        // Otherwise it's a text file
        (triangles.count > 0 && triangles.end() == Some(file_size))
            .then_some(Self { header, triangles })
    }

    fn sample(&self) -> Option<Vec<u8>> {
        let mut sample = self.header.to_vec();
        sample[80..].copy_from_slice(&1u32.to_le_bytes());
        sample.extend(self.triangles.read(0..1)?);
        Some(sample)
    }

    fn read(&self) -> Option<Triangles> {
        merge_vertices(self.triangles.count, |range, merger| {
            let records = self.triangles.read(range)?;
            for record in records.chunks_exact(self.triangles.size) {
                let [normal, a, b, c] = [0, 12, 24, 36].map(|offset| {
                    Vec3::from_array([0, 4, 8].map(|i| Float::Single.read(record, offset + i)))
                });
                let has_color = record[49] & 0x80 != 0;
                if has_color {
                    return None;
                }
                let normal = if is_flat([a, b, c], [normal; 3]) {
                    NO_DIRECTION
                } else {
                    pack_direction(normal)
                };
                for position in [a, b, c] {
                    let vertex = Vertex {
                        position: position.to_array(),
                        normal,
                        ..Vertex::PLAIN
                    };
                    merger.add(vertex, None);
                }
            }
            Some(())
        })
    }
}

impl Ply {
    fn open(path: &Path, file_size: u64) -> Option<Self> {
        let mut file = BufReader::new(File::open(path).ok()?).take(MAX_PLY_HEADER);
        let mut header = String::new();
        while !header.ends_with("\nend_header\n") {
            if file.read_line(&mut header).ok()? == 0 {
                return None;
            }
        }
        let (layout, [vertices, faces]) = parse_ply_header(&header)?;
        let records = |start, (count, size)| Records {
            path: path.to_path_buf(),
            start,
            size,
            count,
        };
        let vertices = records(header.len() as u64, vertices);
        let faces = records(vertices.end()?, faces);
        // Without shared vertices, those that repeat should be merged
        let is_shared = vertices.count != faces.count.checked_mul(3)?;
        let fits = vertices.count >= 3 && faces.count > 0 && faces.end()? <= file_size;
        (is_shared && fits).then_some(Self {
            header,
            vertices,
            faces,
            layout,
        })
    }

    fn sample(&self) -> Option<Vec<u8>> {
        let mut sample = Vec::new();
        for line in self.header.split_inclusive('\n') {
            match line.split_whitespace().collect::<Vec<_>>()[..] {
                ["element", "vertex", _] => sample.extend(b"element vertex 3\n"),
                ["element", "face", _] => sample.extend(b"element face 1\n"),
                _ => sample.extend(line.as_bytes()),
            }
        }
        sample.extend(self.vertices.read(0..3)?);
        let mut face = self.faces.read(0..1)?;
        let corners = &mut face[self.layout.corners..][..13];
        if corners[0] != 3 {
            return None;
        }
        corners[1..].copy_from_slice(bytemuck::bytes_of(&[0, 1, 2].map(u32::to_le)));
        sample.extend(face);
        Some(sample)
    }

    fn read(&self, vertex_colors: VertexColors) -> Option<Triangles> {
        let layout = &self.layout;
        let has_colors = layout.color[0].is_some() && vertex_colors != VertexColors::Ignored;
        let mut vertices = self.vertices.convert(1, |record, vertex| {
            let read = |value: Option<(usize, Float)>| {
                value.map_or(0.0, |(offset, float)| float.read(record, offset))
            };
            let [u, v] = layout.uv.map(read);
            vertex[0] = Vertex {
                position: layout.position.map(read),
                // Images start at the top
                uv: [u, if layout.uv[1].is_some() { 1.0 - v } else { 0.0 }],
                normal: pack_direction(Vec3::from_array(layout.normal.map(read))),
                ..Vertex::PLAIN
            };
            if has_colors {
                vertex[0].color = layout.color.map(|offset| offset.map_or(255, |i| record[i]));
            }
            Some(())
        })?;
        // As when Assimp fills in missing colors
        if has_colors && vertices.par_iter().all(|v: &Vertex| v.color[..3] == [0; 3]) {
            vertices.par_iter_mut().for_each(|v| v.color = [255; 4]);
        }

        let vertex_count = u32::try_from(vertices.len()).ok()?;
        let indices = self.faces.convert(3, |record, indices| {
            let corners = &record[layout.corners..];
            for (i, index) in indices.iter_mut().enumerate() {
                *index = u32::from_le_bytes(bytes(corners, 1 + i * 4));
            }
            let is_valid = corners[0] == 3 && indices.iter().all(|&index| index < vertex_count);
            is_valid.then_some(())
        })?;
        Some(Triangles {
            vertices,
            skins: Vec::new(),
            indices,
        })
    }
}

// The layout, and the number of vertices and faces with the size of each
fn parse_ply_header(header: &str) -> Option<(PlyLayout, [(usize, usize); 2])> {
    let mut lines = header.lines();
    if lines.next()? != "ply" || lines.next()? != "format binary_little_endian 1.0" {
        return None;
    }

    let mut layout = PlyLayout::default();
    let mut elements: Vec<(usize, usize)> = Vec::new();
    let mut has_corners = false;
    for line in lines {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["comment" | "obj_info", ..] | ["end_header"] => {}
            ["element", name, count] => {
                if name != *["vertex", "face"].get(elements.len())? {
                    return None;
                }
                elements.push((count.parse().ok()?, 0));
            }
            [
                "property",
                "list",
                length,
                index,
                "vertex_indices" | "vertex_index",
            ] => {
                let is_face = elements.len() == 2;
                let is_plain = matches!(length, "uchar" | "uint8")
                    && matches!(index, "int" | "int32" | "uint" | "uint32");
                if !is_face || !is_plain || has_corners {
                    return None;
                }
                has_corners = true;
                let (_, size) = elements.last_mut()?;
                layout.corners = *size;
                *size += 1 + 3 * 4;
            }
            ["property", kind, name] => {
                let is_vertex = elements.len() == 1;
                let (_, size) = elements.last_mut()?;
                if is_vertex {
                    layout.add(kind, name, *size)?;
                } else if name == "material_index" {
                    return None;
                }
                *size += match kind {
                    "char" | "int8" | "uchar" | "uint8" => 1,
                    "short" | "int16" | "ushort" | "uint16" => 2,
                    "int" | "int32" | "uint" | "uint32" | "float" | "float32" => 4,
                    "double" | "float64" => 8,
                    _ => return None,
                };
            }
            _ => return None,
        }
    }

    let is_whole = |all: usize, found: usize| found == 0 || found == all;
    let normals = layout.normal.iter().flatten().count();
    let uvs = layout.uv.iter().flatten().count();
    let colors = layout.color[..3].iter().flatten().count();
    let is_plain = layout.position.iter().all(Option::is_some)
        && is_whole(3, normals)
        && is_whole(2, uvs)
        && is_whole(3, colors)
        && (colors > 0 || layout.color[3].is_none());
    let elements = elements.try_into().ok()?;
    (is_plain && has_corners).then_some((layout, elements))
}

impl PlyLayout {
    // Assimp skips the names that aren't here too
    fn add(&mut self, kind: &str, name: &str, offset: usize) -> Option<()> {
        let float = match kind {
            "float" | "float32" => Some((offset, Float::Single)),
            "double" | "float64" => Some((offset, Float::Double)),
            _ => None,
        };
        let slot = match name {
            "x" => &mut self.position[0],
            "y" => &mut self.position[1],
            "z" => &mut self.position[2],
            "nx" => &mut self.normal[0],
            "ny" => &mut self.normal[1],
            "nz" => &mut self.normal[2],
            "u" | "s" | "tx" | "texture_u" => &mut self.uv[0],
            "v" | "t" | "ty" | "texture_v" => &mut self.uv[1],
            _ => {
                let channel = match name {
                    "red" | "r" => 0,
                    "green" | "g" => 1,
                    "blue" | "b" => 2,
                    "alpha" => 3,
                    _ => return Some(()),
                };
                let is_byte = matches!(kind, "uchar" | "uint8");
                let is_new = self.color[channel].replace(offset).is_none();
                return (is_byte && is_new).then_some(());
            }
        };
        let is_new = slot.replace(float?).is_none();
        is_new.then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{material::TextureOverrides, model::ModelData};

    fn assert_same_as_assimp(path: &Path) {
        let overrides = TextureOverrides::default();
        let plain =
            PlainFile::open(path).and_then(|file| ModelData::load_plain(&file, path, overrides));
        let plain = plain.unwrap_or_else(|| panic!("{} was left to Assimp", path.display()));
        let assimp = ModelData::load_with_assimp(path, overrides).unwrap();

        let corners = |model: &ModelData| -> Vec<[u32; 9]> {
            let indices = model.indices.iter();
            indices
                .map(|&index| bytemuck::cast(model.vertices[index as usize]))
                .collect()
        };
        assert_eq!(corners(&plain), corners(&assimp));
        assert_eq!(plain.bounds, assimp.bounds);
        assert_eq!(plain.has_uvs, assimp.has_uvs);
        assert_eq!(plain.coordinate_system, assimp.coordinate_system);
        assert_eq!(plain.instance_centers, assimp.instance_centers);
        assert_eq!(plain.materials.len(), assimp.materials.len());
        let color = |model: &ModelData| model.materials[0].base_color;
        assert_eq!(color(&plain), color(&assimp));
    }

    #[test]
    fn reads_the_same_as_assimp() {
        for name in ["tetrahedron.stl", "tetrahedron.ply"] {
            assert_same_as_assimp(&Path::new("tests/fixtures/plain").join(name));
        }
    }

    #[test]
    fn unusual_files_are_left_to_assimp() {
        let header = "ply\nformat binary_little_endian 1.0\nelement vertex 8\n\
            property float x\nproperty float y\nproperty float z\n\
            element face 12\nproperty list uchar int vertex_indices\nend_header\n";
        assert_eq!(parse_ply_header(header).unwrap().1, [(8, 12), (12, 13)]);
        for (usual, unusual) in [
            ("binary_little_endian", "ascii"),
            ("binary_little_endian", "binary_big_endian"),
            ("float z\n", "float z\nproperty list uchar float extra\n"),
            ("float z\n", "float z\nproperty float red\n"),
            ("float z\n", "float z\nproperty uchar red\n"),
            ("float z\n", "float x\n"),
            ("float z", "half z"),
            ("uchar int", "int int"),
            ("uchar int", "uchar short"),
            ("vertex_indices", "texcoord"),
            (
                "vertex_indices",
                "vertex_indices\nproperty int material_index",
            ),
            (
                "end_header",
                "element edge 1\nproperty int vertex1\nend_header",
            ),
        ] {
            assert!(header.contains(usual));
            let header = header.replace(usual, unusual);
            assert!(parse_ply_header(&header).is_none(), "{unusual}");
        }
        assert!(PlainFile::open(Path::new("tests/fixtures/stl/flat_normals.stl")).is_none());
        assert!(PlainFile::open(Path::new("tests/fixtures/plain")).is_none());

        // Found out while reading it
        let quads = Path::new("tests/fixtures/plain/quads.ply");
        let model = ModelData::load(quads, TextureOverrides::default()).unwrap();
        assert_eq!(model.indices.len(), 6 * 2 * 3);
        let file = PlainFile::open(quads).unwrap();
        assert!(file.sample().is_none() && file.read(VertexColors::Srgb).is_none());
    }

    // Reads one of the tetrahedra after changing its bytes
    fn read_changed(name: &str, change: impl Fn(&mut Vec<u8>)) -> Option<Triangles> {
        let mut data = std::fs::read(Path::new("tests/fixtures/plain").join(name)).unwrap();
        change(&mut data);
        let thread = std::thread::current().id();
        let changed =
            std::env::temp_dir().join(format!("dcat_{}_{thread:?}_{name}", std::process::id()));
        std::fs::write(&changed, data).unwrap();
        let triangles = PlainFile::open(&changed).unwrap().read(VertexColors::Srgb);
        std::fs::remove_file(changed).unwrap();
        triangles
    }

    #[test]
    fn unusual_values_are_left_to_assimp() {
        assert!(read_changed("tetrahedron.stl", |_| {}).is_some());
        let color_a_face = |data: &mut Vec<u8>| *data.last_mut().unwrap() = 0x80;
        assert!(read_changed("tetrahedron.stl", color_a_face).is_none());

        // The last face is a flag, the number of corners, the corners and an area
        assert!(read_changed("tetrahedron.ply", |_| {}).is_some());
        let set = |from_end: usize, value: u8| {
            move |data: &mut Vec<u8>| {
                let index = data.len() - from_end;
                data[index] = value;
            }
        };
        assert!(read_changed("tetrahedron.ply", set(17, 4)).is_none());
        assert!(read_changed("tetrahedron.ply", set(16, 4)).is_some());
        assert!(read_changed("tetrahedron.ply", set(16, 5)).is_none());
    }

    #[test]
    fn missing_colors_are_not_black() {
        let blacken = |data: &mut Vec<u8>| {
            let header = data.windows(11).position(|w| w == b"end_header\n").unwrap() + 11;
            for vertex in &mut data[header..].as_chunks_mut::<50>().0[..5] {
                vertex[38..41].fill(0);
            }
        };
        let triangles = read_changed("tetrahedron.ply", blacken).unwrap();
        assert!(triangles.vertices.iter().all(|v| v.color == [255; 4]));
        let triangles = read_changed("tetrahedron.ply", |_| {}).unwrap();
        assert_eq!(triangles.vertices[1].color, [40, 170, 11, 235]);
    }
}
