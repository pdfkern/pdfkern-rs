//! What Arabic, Hebrew and Thai need: joined letters, the order from right to left, and marks on letters.

#![expect(
    clippy::indexing_slicing,
    reason = "the indexes are places in the list that the function works on"
)]

use std::collections::HashMap;
use std::sync::LazyLock;

use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::document::Document;
use crate::font::Char;
use crate::sfnt::TrueType;

/// The invisible marks that give a text its direction.
const LEFT_TO_RIGHT: char = '\u{200E}';
pub(crate) const RIGHT_TO_LEFT: char = '\u{200F}';
const JOINER: char = '\u{200D}';
const TATWEEL: char = '\u{0640}';
const LAM: char = '\u{0644}';
const SARA_AM: char = '\u{0E33}';
const NIKHAHIT: char = '\u{0E4D}';

/// Reports the invisible characters that only direct the layout.
fn is_control(r: char) -> bool {
    matches!(r, '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Reports an accent, a vowel or a tone mark that stands on a letter.
fn is_mark(r: char) -> bool {
    r >= '\u{300}' && r.general_category() == GeneralCategory::NonspacingMark
}

fn is_digit(r: char) -> bool {
    r.general_category() == GeneralCategory::DecimalNumber
}

impl Document {
    /// `txt` with the glyph of every character, in the order of reading.
    pub(crate) fn logical(&mut self, txt: &str) -> Vec<Char> {
        let list = self.glyphs(txt);
        self.shape(list)
    }

    /// Finds the characters of `txt` in the fonts, each on its own.
    pub(crate) fn glyphs(&self, txt: &str) -> Vec<Char> {
        let mut list: Vec<Char> = Vec::with_capacity(txt.len());
        let mut i = 0;
        while let Some(r) = txt[i..].chars().next() {
            if !self.alias.is_empty() && txt[i..].starts_with(&self.alias) {
                // a fallback when the current font has no digits
                let mut c = Char {
                    at: i,
                    alias: true,
                    ..Char::new('0', self.char('0').font)
                };
                c.count = self.alias.chars().map(|r| self.char(r).count).sum();
                c.width = c.count;
                list.push(c);
                i += self.alias.len();
                continue;
            }
            if is_control(r) {
                list.push(Char {
                    at: i,
                    hidden: true,
                    ..Char::new(r, self.state.font.unwrap_or_default())
                });
            } else if r >= ' ' && r != '\u{7F}' || r == '\t' {
                let mut c = self.char(r);
                c.at = i;
                // its ring is between the letter and a tone mark, so the tone mark goes on the ring
                if r == SARA_AM
                    && let Some(ring) = self.char_of(c.font, NIKHAHIT)
                {
                    let tones = list
                        .iter()
                        .rev()
                        .take_while(|c| matches!(c.r, '\u{0E48}'..='\u{0E4B}'))
                        .count();
                    if tones > 0 {
                        list.insert(
                            list.len() - tones,
                            Char {
                                at: i,
                                hidden: true,
                                ..ring
                            },
                        );
                    }
                }
                if c.r == ' ' {
                    c.count += self.word_gap();
                }
                list.push(c);
            }
            i += r.len_utf8();
        }
        list
    }

    /// Lets the characters of a text change their neighbours.
    pub(crate) fn shape(&mut self, mut list: Vec<Char>) -> Vec<Char> {
        if list
            .iter()
            .any(|c| c.hidden || is_mark(c.r) || is_arabic(c.r))
        {
            list = self.join_arabic(&list);
            self.place_marks(&mut list);
        }
        self.kern(&mut list);
        list
    }

    /// Gives each letter the distance from the one before it.
    fn kern(&mut self, list: &mut [Char]) {
        if self.state.no_kerning || self.tfpdf {
            return;
        }
        let mut last: Option<Char> = None;
        for c in list.iter_mut().filter(|c| !c.hidden && !c.mark) {
            if let Some(last) = last
                && !c.alias
                && !last.alias
                && c.font == last.font
                && c.run == last.run
                && let font = &mut self.all_fonts[c.font]
                && let Some(ttf) = &font.ttf
            {
                c.kern = ttf.kern(&mut font.kerned, last.code, c.code);
            }
            last = Some(*c);
        }
    }
}

fn is_arabic(r: char) -> bool {
    matches!(r, '\u{0600}'..='\u{06FF}')
}

/// The first of the joined forms of a letter and how many it has: alone, at the end, at the start and in the middle of a
/// word. A letter with two forms does not join the next one.
static ARABIC_FORMS: LazyLock<HashMap<char, (u32, u32)>> = LazyLock::new(|| {
    let mut forms = HashMap::new();
    for (count, mut first, letters) in [
        (1, 0xFE80, "\u{0621}"),
        (2, 0xFE81, "\u{0622}\u{0623}\u{0624}\u{0625}"),
        (4, 0xFE89, "\u{0626}"),
        (2, 0xFE8D, "\u{0627}"),
        (4, 0xFE8F, "\u{0628}"),
        (2, 0xFE93, "\u{0629}"),
        (4, 0xFE95, "\u{062A}\u{062B}\u{062C}\u{062D}\u{062E}"),
        (2, 0xFEA9, "\u{062F}\u{0630}\u{0631}\u{0632}"),
        (
            4,
            0xFEB1,
            "\u{0633}\u{0634}\u{0635}\u{0636}\u{0637}\u{0638}\u{0639}\u{063A}",
        ),
        (
            4,
            0xFED1,
            "\u{0641}\u{0642}\u{0643}\u{0644}\u{0645}\u{0646}\u{0647}",
        ),
        (2, 0xFEED, "\u{0648}\u{0649}"),
        (4, 0xFEF1, "\u{064A}"),
        // Persian, Urdu, Kurdish, Sindhi, Uyghur
        (2, 0xFB50, "\u{0671}"),
        (
            4,
            0xFB52,
            "\u{067B}\u{067E}\u{0680}\u{067A}\u{067F}\u{0679}",
        ),
        (
            4,
            0xFB6A,
            "\u{06A4}\u{06A6}\u{0684}\u{0683}\u{0686}\u{0687}",
        ),
        (
            2,
            0xFB82,
            "\u{068D}\u{068C}\u{068E}\u{0688}\u{0698}\u{0691}",
        ),
        (4, 0xFB8E, "\u{06A9}\u{06AF}\u{06B3}\u{06B1}"),
        (2, 0xFB9E, "\u{06BA}"),
        (4, 0xFBA0, "\u{06BB}"),
        (2, 0xFBA4, "\u{06C0}"),
        (4, 0xFBA6, "\u{06C1}\u{06BE}"),
        (2, 0xFBAE, "\u{06D2}\u{06D3}"),
        (4, 0xFBD3, "\u{06AD}"),
        (2, 0xFBD7, "\u{06C7}\u{06C6}\u{06C8}"),
        (2, 0xFBDE, "\u{06CB}\u{06C5}\u{06C9}"),
        (4, 0xFBE4, "\u{06D0}"),
        (4, 0xFBFC, "\u{06CC}"),
    ] {
        for r in letters.chars() {
            forms.insert(r, (first, count));
            first += count;
        }
    }
    forms
});

/// Reports that one of the letters, the nearest that is no mark, joins another with at least `forms` forms.
fn joins<'a>(mut letters: impl Iterator<Item = &'a Char>, forms: u32) -> bool {
    letters.find(|c| !is_mark(c.r)).is_some_and(|c| {
        matches!(c.r, TATWEEL | JOINER)
            || ARABIC_FORMS
                .get(&c.r)
                .is_some_and(|(_, count)| *count >= forms)
    })
}

impl Document {
    /// Gives the letters the form that joins their neighbours, when the font has it.
    fn join_arabic(&self, list: &[Char]) -> Vec<Char> {
        let form_of = |c: &Char, form: u32| self.char_of(c.font, char::from_u32(form)?);
        let mut out = Vec::with_capacity(list.len());
        let mut i = 0;
        while let Some(c) = list.get(i) {
            i += 1;
            let Some(&(first, count)) = ARABIC_FORMS.get(&c.r) else {
                out.push(*c);
                continue;
            };
            let before = u32::from(count >= 2 && joins(list[..i - 1].iter().rev(), 4));
            if c.r == LAM
                && let Some(next) = list.get(i)
            {
                // one glyph for two letters
                let ligature = match next.r {
                    '\u{0622}' => 0xFEF5,
                    '\u{0623}' => 0xFEF7,
                    '\u{0625}' => 0xFEF9,
                    '\u{0627}' => 0xFEFB,
                    _ => 0,
                };
                if ligature != 0
                    && let Some(both) = form_of(c, ligature + before)
                {
                    // The text of the glyph stays the character of the ligature: viewers turn a text of two letters around.
                    out.push(Char {
                        at: c.at,
                        run: c.run,
                        ..both
                    });
                    i += 1;
                    continue;
                }
            }
            let after = if count == 4 && joins(list[i..].iter(), 2) {
                2
            } else {
                0
            };
            let joined = form_of(c, first + before + after);
            out.push(joined.map_or(*c, |joined| Char {
                at: c.at,
                run: c.run,
                r: c.r,
                ..joined
            }));
        }
        out
    }

    /// Puts accents, vowels and tone marks where the font wants them on their letter.
    fn place_marks(&self, list: &mut [Char]) {
        let (mut base, mut pen) = (0, 0); // pen is how far it moved since the start of the letter: a mark can have a width too
        for i in 0..list.len() {
            if i > base && !list[i - 1].hidden {
                pen += list[i - 1].width;
            }
            let c = list[i];
            if !is_mark(c.r) {
                if !c.hidden {
                    (base, pen) = (i, 0);
                }
                continue;
            }
            if i == base {
                continue;
            }
            list[i].mark = true;
            for before in list[base + 1..i].iter_mut().rev().take_while(|c| c.hidden) {
                before.mark = true; // it must not take the mark away from its letter
            }
            let letter = list[base];
            let Some(ttf) = self.all_fonts[c.font]
                .ttf
                .as_ref()
                .filter(|_| c.font == letter.font)
            else {
                continue;
            };
            let mut place = ttf.attach(&ttf.on_letters, letter.code, c.code);
            let mut at = pen;
            for other in list[base + 1..i].iter().rev().take(8) {
                // on another mark, a letter has only a few
                if !other.hidden {
                    at -= other.width;
                }
                if let Some((x, y)) = other.placed
                    && let Some((dx, dy)) = ttf.attach(&ttf.on_marks, other.code, c.code)
                {
                    place = Some((at + x + dx, y + dy));
                    break;
                }
            }
            let place = place
                .or_else(|| place_hebrew(ttf, &letter, &c))
                .or_else(|| {
                    // the font drew it from the start of the letter
                    (c.width == 0 && is_right_to_left(letter.r)).then_some((0, 0))
                });
            if let Some((x, y)) = place {
                let c = &mut list[i];
                c.placed = Some((x - pen, y));
                (c.width, c.count) = (0, 0);
            }
        }
    }
}

/// Where a dot or a vowel belongs on a Hebrew letter, for a font that does not tell it. The font can have a glyph for the
/// two. Else the place is that of the fonts that do tell it, such as Noto Sans Hebrew.
fn place_hebrew(f: &TrueType, letter: &Char, mark: &Char) -> Option<(i64, i64)> {
    const ALEF: u32 = 'א' as u32;
    const HOLAM: char = '\u{5B9}';
    const HOLAM_FOR_VAV: char = '\u{5BA}';
    const DAGESH: char = '\u{5BC}';
    let both = match (mark.r, letter.r) {
        ('\u{5C1}', 'ש') => Some('\u{FB2A}'),
        ('\u{5C2}', 'ש') => Some('\u{FB2B}'),
        (HOLAM, 'ו') => Some('\u{FB4B}'),
        (DAGESH, 'א'..='ת') => char::from_u32(0xFB30 + u32::from(letter.r) - ALEF),
        _ => None,
    };
    if let Some(place) = both.and_then(|both| f.place_in(f.glyph(both), letter.code, mark.code)) {
        return Some(place);
    }
    let (on, own) = (f.outline(letter.code), f.outline(mark.code));
    if !matches!(letter.r, 'א'..='\u{5F2}' | '\u{FB1D}'..='\u{FB4F}')
        || on.len() == 0
        || own.len() == 0
    {
        return None;
    }
    let middle = (own.i16(2) + own.i16(6)) / 2;
    let x = match mark.r {
        // over the left edge, which is high in a lamed
        HOLAM | HOLAM_FOR_VAV => {
            f.scale(on.i16(2) - middle) - if letter.r == 'ל' { 70 } else { 0 }
        }
        '\u{5B0}'..=DAGESH | '\u{5C7}' => {
            // in the middle, or under the stem
            let stem = match letter.r {
                'ד' if mark.r != DAGESH => 100,
                'ר' if mark.r != DAGESH => 165,
                _ => 0,
            };
            f.scale((on.i16(2) + on.i16(6)) / 2 - middle) + stem
        }
        _ => return None,
    };
    Some((x, 0))
}

/// The classes of the bidirectional algorithm (Unicode Standard Annex 9) that make a difference here.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Neutral,
    Left,
    Right,
    Number,
    /// A comma or a colon: a part of the number when it is between digits.
    Separator,
    /// A percent or a currency sign: a part of the number next to it.
    NumberEnd,
}

fn direction_of(c: &Char) -> Class {
    match c.r {
        _ if c.alias => Class::Number,
        '0'..='9' | '\u{0660}'..='\u{0669}' | '\u{06F0}'..='\u{06F9}' => Class::Number,
        RIGHT_TO_LEFT => Class::Right,
        r if is_right_to_left(r) => Class::Right,
        LEFT_TO_RIGHT => Class::Left,
        r if r.general_category_group() == GeneralCategoryGroup::Letter => Class::Left,
        '.' | ',' | ':' | '/' | '+' | '-' => Class::Separator,
        '#' | '%' | '°' | '$' | '€' | '£' | '¥' => Class::NumberEnd,
        _ => Class::Neutral,
    }
}

fn is_right_to_left(r: char) -> bool {
    match r {
        '\u{0590}'..='\u{08FF}' => !is_mark(r),
        '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}' => true,
        '\u{10800}'..='\u{10FFF}' | '\u{1E800}'..='\u{1EFFF}' => true,
        _ => false,
    }
}

/// The mark that gives a line of the text its direction, which is that of the first letter. None when no letter goes from
/// right to left.
pub(crate) fn text_direction(list: &[Char]) -> Option<char> {
    let mut first = None;
    for c in list.iter().filter(|c| !c.mark) {
        match direction_of(c) {
            Class::Right => return first.or(Some(RIGHT_TO_LEFT)),
            Class::Left => first = Some(LEFT_TO_RIGHT),
            _ => {}
        }
    }
    None
}

fn mirrored(r: char) -> Option<char> {
    Some(match r {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => return None,
    })
}

/// A letter with its marks.
struct Unit {
    from: usize,
    to: usize,
    level: u8,
    kern: i64,
}

impl Document {
    /// The list in the order of drawing, from left to right.
    pub(crate) fn visual(&self, list: Vec<Char>) -> Vec<Char> {
        let mut list = self.reorder(list);
        list.retain(|c| !c.hidden);
        list
    }

    /// Puts the characters from left to right. The text has the direction of its first letter. This is the algorithm of
    /// Unicode without embeddings and without its rule for pairs of brackets.
    fn reorder(&self, mut list: Vec<Char>) -> Vec<Char> {
        let mut class: Vec<Class> = Vec::with_capacity(list.len());
        for c in &list {
            let before = class.last().copied().filter(|_| c.mark);
            class.push(before.unwrap_or_else(|| direction_of(c)));
        }
        if !class.contains(&Class::Right) {
            return list;
        }
        let first = class
            .iter()
            .find(|c| matches!(c, Class::Left | Class::Right));
        let base = first.copied().unwrap_or(Class::Right);
        let level = levels(&mut class, base, &list);

        let mut units: Vec<Unit> = Vec::with_capacity(list.len());
        for (i, c) in list.iter().enumerate() {
            let mut kern = c.kern;
            if let Some(before) = units.last_mut() {
                if c.mark {
                    before.to = i + 1;
                    continue;
                }
                if before.level != level[i] {
                    kern = 0; // they will not stand side by side
                }
            }
            units.push(Unit {
                from: i,
                to: i + 1,
                level: level[i],
                kern,
            });
        }
        for deep in [2, 1] {
            for part in units.chunk_by_mut(|a, b| (a.level >= deep) == (b.level >= deep)) {
                if part[0].level >= deep {
                    part.reverse();
                }
            }
        }
        let mut out = Vec::with_capacity(list.len());
        let mut between = 0; // the space before the next letter that comes from the one before it
        for u in units {
            let mut kern = between;
            // the letter that is read before it stands to its right
            (between, kern) = if u.level == 1 {
                (u.kern, kern)
            } else {
                (0, kern + u.kern)
            };
            let c = &mut list[u.from];
            if u.level == 1
                && let Some(m) = mirrored(c.r)
            {
                let other = self.char_of(c.font, m).unwrap_or_else(|| self.char(m));
                *c = Char {
                    count: c.count,
                    at: c.at,
                    run: c.run,
                    ..other
                };
            }
            c.kern = kern;
            out.extend_from_slice(&list[u.from..u.to]);
        }
        out
    }
}

/// How deep each character is in parts of the other direction: even numbers go from left to right, odd ones from right to
/// left.
fn levels(class: &mut [Class], base: Class, list: &[Char]) -> Vec<u8> {
    use Class::{Left, Neutral, Number, NumberEnd, Right, Separator};
    let n = class.len();
    for i in 1..n.saturating_sub(1) {
        if class[i] == Separator && class[i - 1] == Number && class[i + 1] == Number {
            class[i] = Number;
        }
    }
    for i in 1..n {
        if class[i] == NumberEnd && class[i - 1] == Number {
            class[i] = Number;
        }
    }
    for i in (1..n).rev() {
        if class[i - 1] == NumberEnd && class[i] == Number {
            class[i - 1] = Number;
        }
    }
    let mut strong = base;
    for c in class.iter_mut() {
        match *c {
            Left | Right => strong = *c,
            Number if strong == Left => *c = Left,
            Separator | NumberEnd => *c = Neutral,
            _ => {}
        }
    }
    let mut level = Vec::with_capacity(n);
    let side = |c| if c == Number { Right } else { c };
    let mut before = base;
    for part in class.chunk_by(|a, b| a == b) {
        let end = level.len() + part.len();
        let mut direction = part[0];
        if direction == Neutral {
            // as its neighbours when they agree
            let after = class.get(end).copied().unwrap_or(base);
            direction = if side(before) == side(after) {
                side(before)
            } else {
                base
            };
        }
        before = direction;
        let deep = match direction {
            Number => 2,
            Right => 1,
            _ if base == Right => 2,
            _ => 0,
        };
        level.resize(end, deep);
    }
    // spaces at the end belong to the text, not to its last word
    for (level, _) in level
        .iter_mut()
        .zip(list)
        .rev()
        .take_while(|(_, c)| c.r == ' ' || c.hidden)
    {
        *level = u8::from(base == Right);
    }
    level
}

/// Reports that a line of Thai may end between `a` and `b`. Thai has no spaces between words. A line can end between two
/// letters that belong to different syllables; the words are not known.
pub(crate) fn breaks_thai(a: char, b: char) -> bool {
    const THAI: std::ops::RangeInclusive<char> = '\u{0E01}'..='\u{0E5B}';
    THAI.contains(&a)
        && THAI.contains(&b)
        && !is_mark(b)
        && !(is_digit(a) && is_digit(b))
        && !"ะาำๅๆฯ".contains(b)
        && !"เแโใไ".contains(a)
}
