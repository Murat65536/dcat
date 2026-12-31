use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3};
use rayon::prelude::*;

// The shader works out flat normals itself, and is told so with this
pub const NO_DIRECTION: u32 = 0x8000_8000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
    // From pack_direction
    pub normal: u32,
    pub tangent: u32,
    pub bitangent: u32,
    // In sRGB, with a linear alpha
    pub color: [u8; 4],
}

impl Vertex {
    // White and flat, with the tangents of a flat surface
    pub const PLAIN: Self = Self {
        position: [0.0; 3],
        uv: [0.0; 2],
        normal: NO_DIRECTION,
        // Along X
        tangent: 0x0000_7fff,
        // Along Z
        bitangent: 0,
        color: [255; 4],
    };
}

// The bones that move a vertex. Still models have none.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Skin {
    pub bones: [u16; 4],
    // These add up to u16::MAX
    pub weights: [u16; 4],
}

impl Skin {
    pub fn new(bones: [u16; 4], weights: [f32; 4]) -> Self {
        let scale = f32::from(u16::MAX) / weights.iter().sum::<f32>();
        let mut packed = weights.map(|weight| (weight * scale).round() as u16);
        // Rounding would otherwise move vertices that are far from the origin
        let error = i32::from(u16::MAX) - packed.iter().map(|&w| i32::from(w)).sum::<i32>();
        if let Some(strongest) = packed.iter_mut().max() {
            *strongest = (i32::from(*strongest) + error) as u16;
        }
        Self {
            bones,
            weights: packed,
        }
    }

    pub fn apply(&self, position: [f32; 3], bones: &[Mat4]) -> Vec3 {
        let skin: Mat4 = self
            .bones
            .iter()
            .zip(self.weights)
            .filter(|&(_, weight)| weight > 0)
            .map(|(&bone, weight)| {
                let bone = bones.get(usize::from(bone)).copied();
                bone.unwrap_or(Mat4::IDENTITY) * (f32::from(weight) / f32::from(u16::MAX))
            })
            .fold(Mat4::ZERO, |sum, matrix| sum + matrix);
        skin.transform_point3(Vec3::from(position))
    }
}

// Projects it onto an octahedron, which unfolds into a square
pub fn pack_direction(direction: Vec3) -> u32 {
    let Some(direction) = direction.try_normalize() else {
        return NO_DIRECTION;
    };
    let mut point = direction.truncate() / direction.abs().element_sum();
    if direction.z < 0.0 {
        point = (Vec2::ONE - Vec2::new(point.y, point.x).abs()) * point.signum();
    }
    let [x, y] = point
        .to_array()
        .map(|value| (value * f32::from(i16::MAX)).round() as i16 as u16);
    u32::from(x) | u32::from(y) << 16
}

pub fn is_flat(corners: [Vec3; 3], normals: [Vec3; 3]) -> bool {
    let [a, b, c] = corners;
    let flat = (b - a).cross(c - a).normalize_or_zero();
    normals
        .iter()
        .all(|normal| normal.normalize_or_zero().dot(flat) > 0.99999)
}

#[derive(Default)]
pub struct Triangles {
    pub vertices: Vec<Vertex>,
    // One for each vertex, or none
    pub skins: Vec<Skin>,
    pub indices: Vec<u32>,
}

// Many files repeat a vertex for every triangle it's in. Assimp can merge them,
// but takes seconds for a million triangles. `read` adds the corners of a range
// of triangles, or gives up.
pub fn merge_vertices(
    triangles: usize,
    read: impl Fn(Range<usize>, &mut VertexMerger) -> Option<()> + Sync,
) -> Option<Triangles> {
    // Few enough for the processor's cache
    const CHUNK: usize = 1 << 15;
    let merge_chunk = |chunk: usize| {
        let range = chunk * CHUNK..((chunk + 1) * CHUNK).min(triangles);
        let mut merger = VertexMerger::new(range.len() * 3);
        read(range, &mut merger)?;
        Some(merger.triangles)
    };
    if triangles <= CHUNK {
        return merge_chunk(0);
    }
    let chunks: Option<Vec<Triangles>> = (0..triangles.div_ceil(CHUNK))
        .into_par_iter()
        .map(merge_chunk)
        .collect();
    Some(join(chunks?))
}

// Merges vertices that are in several chunks. They're dealt out by their hash,
// so that equal ones meet and every thread can work alone.
fn join(chunks: Vec<Triangles>) -> Triangles {
    const SHARES: usize = 16;
    let dealt: Vec<[Vec<u32>; SHARES]> = chunks
        .par_iter()
        .map(|chunk| {
            let mut shares = [const { Vec::new() }; SHARES];
            for (i, vertex) in (0..).zip(&chunk.vertices) {
                // Its low bits pick the slot in the table
                let share = hash(vertex) >> 24;
                shares[share as usize % SHARES].push(i);
            }
            shares
        })
        .collect();

    // With where each of the chunks' vertices went
    let shares: Vec<(Triangles, Vec<Vec<u32>>)> = (0..SHARES)
        .into_par_iter()
        .map(|share| {
            let count = dealt.iter().map(|shares| shares[share].len()).sum();
            let mut merger = VertexMerger::new(count);
            let moved = chunks.iter().zip(&dealt).map(|(chunk, shares)| {
                let vertices = shares[share].iter().map(|&i| i as usize);
                vertices
                    .map(|i| merger.index_of(chunk.vertices[i], chunk.skins.get(i).copied()))
                    .collect()
            });
            let moved = moved.collect();
            (merger.triangles, moved)
        })
        .collect();
    let mut first = 0;
    let firsts: Vec<u32> = shares
        .iter()
        .map(|(share, _)| {
            let start = first;
            first += share.vertices.len() as u32;
            start
        })
        .collect();

    let indices: Vec<Vec<u32>> = chunks
        .into_par_iter()
        .enumerate()
        .map(|(c, mut chunk)| {
            let mut joined = vec![0; chunk.vertices.len()];
            for (share, (_, moved)) in shares.iter().enumerate() {
                for (&from, to) in dealt[c][share].iter().zip(&moved[c]) {
                    joined[from as usize] = firsts[share] + to;
                }
            }
            for index in &mut chunk.indices {
                *index = joined[*index as usize];
            }
            chunk.indices
        })
        .collect();
    Triangles {
        vertices: concat(shares.iter().map(|(share, _)| &share.vertices)),
        skins: concat(shares.iter().map(|(share, _)| &share.skins)),
        indices: concat(indices.iter()),
    }
}

fn concat<'a, T: Copy + 'a>(parts: impl Iterator<Item = &'a Vec<T>> + Clone) -> Vec<T> {
    let mut all = Vec::with_capacity(parts.clone().map(Vec::len).sum());
    for part in parts {
        all.extend_from_slice(part);
    }
    all
}

pub struct VertexMerger {
    triangles: Triangles,
    table: Vec<u32>,
}

impl VertexMerger {
    const EMPTY: u32 = u32::MAX;

    fn new(max_vertices: usize) -> Self {
        Self {
            triangles: Triangles::default(),
            table: vec![Self::EMPTY; (max_vertices * 2).next_power_of_two()],
        }
    }

    pub fn add(&mut self, vertex: Vertex, skin: Option<Skin>) {
        let index = self.index_of(vertex, skin);
        self.triangles.indices.push(index);
    }

    fn index_of(&mut self, vertex: Vertex, skin: Option<Skin>) -> u32 {
        let Triangles {
            vertices, skins, ..
        } = &mut self.triangles;
        let words: [u32; 9] = bytemuck::cast(vertex);
        let mut slot = hash(&vertex) as usize % self.table.len();
        loop {
            let index = self.table[slot];
            if index == Self::EMPTY {
                self.table[slot] = vertices.len() as u32;
                vertices.push(vertex);
                skins.extend(skin);
                return self.table[slot];
            }
            let existing: [u32; 9] = bytemuck::cast(vertices[index as usize]);
            if existing == words && skins.get(index as usize).copied() == skin {
                return index;
            }
            slot = (slot + 1) % self.table.len();
        }
    }
}

fn hash(vertex: &Vertex) -> u32 {
    let words: [u32; 9] = bytemuck::cast(*vertex);
    let hash = words.iter().fold(0, |hash: u64, &word| {
        (hash.rotate_left(5) ^ u64::from(word)).wrapping_mul(0x517c_c1b7_2722_0a95)
    });
    // The low bits are the least mixed
    (hash >> 32) as u32
}

#[cfg(test)]
pub mod tests {
    use super::*;

    // As in shader.wgsl
    pub fn unpack_direction(packed: u32) -> Vec3 {
        if packed == NO_DIRECTION {
            return Vec3::ZERO;
        }
        let [x, y] = [packed as u16, (packed >> 16) as u16]
            .map(|value| f32::from(value as i16) / f32::from(i16::MAX));
        let z = 1.0 - x.abs() - y.abs();
        let folded = (-z).max(0.0);
        Vec3::new(x - folded.copysign(x), y - folded.copysign(y), z).normalize()
    }

    #[test]
    fn directions_survive_packing() {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            assert_eq!(unpack_direction(pack_direction(axis)), axis);
            assert_eq!(unpack_direction(pack_direction(-axis)), -axis);
        }
        for i in 0..10_000 {
            // Spread evenly over a sphere
            let y = 1.0 - (i as f32 + 0.5) / 5000.0;
            let (sin, cos) = (i as f32 * 2.399_963).sin_cos();
            let radius = (1.0 - y * y).sqrt();
            let direction = Vec3::new(radius * cos, y, radius * sin);
            let packed = pack_direction(direction * 3.0);
            assert_ne!(packed, NO_DIRECTION);
            let unpacked = unpack_direction(packed);
            assert!(
                unpacked.abs_diff_eq(direction, 1e-4),
                "{unpacked} != {direction}"
            );
        }
    }

    #[test]
    fn broken_directions_are_marked() {
        for broken in [Vec3::ZERO, Vec3::NAN, Vec3::INFINITY] {
            assert_eq!(pack_direction(broken), NO_DIRECTION);
        }
    }

    #[test]
    fn weights_add_up_exactly() {
        for weights in [
            [1.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, 0.0],
            [0.7, 0.1, 0.1, 0.1],
            [0.3, 0.3, 0.3, 0.3],
            [0.123, 0.456, 0.0001, 0.42],
        ] {
            let packed = Skin::new([0; 4], weights).weights;
            let sum: u32 = packed.iter().map(|&w| u32::from(w)).sum();
            assert_eq!(sum, 65535, "{weights:?} became {packed:?}");
            let total: f32 = weights.iter().sum();
            for (weight, packed) in weights.iter().zip(packed) {
                assert!((weight / total - f32::from(packed) / 65535.0).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn only_repeated_vertices_are_merged() {
        let vertex = |x: f32, normal| Vertex {
            position: [x, 0.0, 0.0],
            uv: [0.5, 0.25],
            normal: pack_direction(normal),
            tangent: pack_direction(Vec3::X),
            bitangent: pack_direction(Vec3::Z),
            color: [10, 20, 30, 255],
        };
        let vertices = [
            vertex(0.0, Vec3::Z),
            vertex(1.0, Vec3::Z),
            vertex(1.0, Vec3::X),
        ];
        let merge = |corners: &[(Vertex, Option<Skin>)]| {
            merge_vertices(corners.len() / 3, |range, merger| {
                for &(vertex, skin) in &corners[range.start * 3..range.end * 3] {
                    merger.add(vertex, skin);
                }
                Some(())
            })
            .unwrap()
        };
        let merged = merge(&[0, 1, 1, 2, 0, 2].map(|i: usize| (vertices[i], None)));
        assert_eq!(merged.indices, [0, 1, 1, 2, 0, 2]);
        assert_eq!(merged.vertices.len(), 3);
        for (merged, original) in merged.vertices.iter().zip(&vertices) {
            assert_eq!(bytemuck::bytes_of(merged), bytemuck::bytes_of(original));
        }

        let [left, right] = [1, 2].map(|bone| Skin::new([bone, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]));
        let merged = merge(&[left, right, left].map(|skin| (vertices[0], Some(skin))));
        assert_eq!(merged.indices, [0, 1, 0]);
        assert_eq!(merged.skins, [left, right]);

        // Enough for several threads, with every vertex used all over
        let corner = |i: usize| (vertex((i * 7 % 1000) as f32, Vec3::Z), None);
        let corners: Vec<_> = (0..300_000).map(corner).collect();
        let merged = merge(&corners);
        assert_eq!(merged.vertices.len(), 1000);
        for (&index, (original, _)) in merged.indices.iter().zip(&corners) {
            assert_eq!(merged.vertices[index as usize].position, original.position);
        }
    }

    #[test]
    fn plain_tangents_are_packed_right() {
        assert_eq!(Vertex::PLAIN.tangent, pack_direction(Vec3::X));
        assert_eq!(Vertex::PLAIN.bitangent, pack_direction(Vec3::Z));
    }
}
