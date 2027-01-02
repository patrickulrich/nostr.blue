#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SquareCoord {
    pub file: char,
    pub rank: char,
}

impl SquareCoord {
    pub fn new(file: char, rank: char) -> Self {
        Self { file, rank }
    }

    pub fn is_light(&self) -> bool {
        let f = (self.file as u8 - b'a') % 2;
        let r = (self.rank as u8 - b'1') % 2;
        f != r
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PromotionPiece {
    Queen,
    Rook,
    Bishop,
    Knight,
}

impl PromotionPiece {
    pub fn to_piece_char(self) -> char {
        match self {
            Self::Queen => 'Q',
            Self::Rook => 'R',
            Self::Bishop => 'B',
            Self::Knight => 'N',
        }
    }
}
