//! Wire types for the first attended desktop protocol. Integers are big endian.
use anyhow::{Result, bail, ensure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Vp8,
}

#[derive(Clone, Copy, Debug)]
pub struct VideoFormat {
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
}

impl VideoFormat {
    pub fn bytes(self) -> [u8; 5] {
        let [a, b] = self.width.to_be_bytes();
        let [c, d] = self.height.to_be_bytes();
        [
            match self.codec {
                Codec::H264 => 1,
                Codec::Vp8 => 2,
            },
            a,
            b,
            c,
            d,
        ]
    }
    pub fn parse([tag, a, b, c, d]: [u8; 5]) -> Result<Self> {
        let codec = match tag {
            1 => Codec::H264,
            2 => Codec::Vp8,
            _ => bail!("unsupported desktop codec"),
        };
        let width = u16::from_be_bytes([a, b]);
        let height = u16::from_be_bytes([c, d]);
        ensure!(
            (1..=8192).contains(&width) && (1..=8192).contains(&height),
            "invalid monitor dimensions"
        );
        Ok(Self {
            codec,
            width,
            height,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub vk: u8,
    pub scan: u8,
    pub extended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Move(u16, u16),
    Key(Key, bool),
    Button(u8, bool),
    Wheel(i16, bool),
    ReleaseAll,
}

impl Input {
    pub fn bytes(self) -> [u8; 5] {
        match self {
            Self::Move(x, y) => {
                let [a, b] = x.to_be_bytes();
                let [c, d] = y.to_be_bytes();
                [1, a, b, c, d]
            }
            Self::Key(k, down) => [2, k.vk, k.scan, k.extended as u8, down as u8],
            Self::Button(button, down) => [3, button, down as u8, 0, 0],
            Self::Wheel(delta, horizontal) => {
                let [a, b] = delta.to_be_bytes();
                [4, a, b, horizontal as u8, 0]
            }
            Self::ReleaseAll => [5, 0, 0, 0, 0],
        }
    }
    pub fn parse(bytes: [u8; 5]) -> Result<Self> {
        Ok(match bytes {
            [1, a, b, c, d] => Self::Move(u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])),
            [2, vk @ 1..=254, scan @ 0..=127, ext @ 0..=1, down @ 0..=1] => Self::Key(
                Key {
                    vk,
                    scan,
                    extended: ext != 0,
                },
                down != 0,
            ),
            [3, b @ 0..=4, d @ 0..=1, 0, 0] => Self::Button(b, d != 0),
            [4, a, b, h @ 0..=1, 0] => Self::Wheel(i16::from_be_bytes([a, b]), h != 0),
            [5, 0, 0, 0, 0] => Self::ReleaseAll,
            _ => bail!("invalid desktop input record"),
        })
    }
}
