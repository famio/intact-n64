//! What the PIF does with its 64 bytes: a packet for each channel, sent to what is plugged in
//! there, and the answers put in place.

use crate::Pad;
use crate::save::Save;
use crate::slot::Slot;

/// In the length of an answer: nobody there, or not what was asked for.
const ABSENT: u8 = 0x80;
const WRONG: u8 = 0x40;

/// How long a byte takes, in CPU cycles: 32 us, for a bit takes 4 either way, says n64brew's
/// "Joybus Protocol". The bit that ends each half is left out, being next to nothing.
const BYTE: u64 = 3_000;
/// The wait for an answer, or for none to come: 62.5 us, which that page has as the longest a
/// controller may take to begin one.
///
/// Pokémon Stadium 2 counts on all this taking its time: its Game Boy never starts if the game's
/// ROM is there before the logo has come down.
const WAIT: u64 = 5_859;

/// Does what the packets ask for, and tells how many CPU cycles that takes.
pub fn run(
    pif: &mut [u8; 64],
    pads: &[Option<Pad>; 4],
    slots: &mut [Slot; 4],
    save: &mut Save,
) -> u64 {
    let mut time = 0;
    let mut at = 0;
    let mut channel = 0;
    while at < 63 {
        let send = pif[at];
        match send {
            // Skip a channel, or a byte; or nothing more.
            0 => channel += 1,
            0xFF => {}
            0xFE => break,
            // Reset the channel.
            0xFD => channel += 1,
            _ => {
                let length_at = at + 1;
                let send = send as usize & 0x3F;
                let Some(&receive) = pif[..63].get(length_at) else { break };
                let data = length_at + 1;
                let receive = receive as usize & 0x3F;
                let Some(command) = pif[..63].get(data..data + send) else { break };
                let answer = answer(channel, command, pads, slots, save);
                let answered = answer.as_ref().map_or(0, |answer| receive.min(answer.len()));
                time += WAIT + (send + answered) as u64 * BYTE;
                if data + send + receive > 63 {
                    break;
                }
                pif[length_at] &= 0x3F;
                match answer {
                    Some(answer) => {
                        let room = &mut pif[data + send..][..receive];
                        for (to, from) in room.iter_mut().zip(&answer) {
                            *to = *from;
                        }
                        if receive > answer.len() {
                            pif[length_at] |= WRONG;
                        }
                    }
                    None => pif[length_at] |= ABSENT,
                }
                at = data + send + receive;
                channel += 1;
                continue;
            }
        }
        at += 1;
    }
    time
}

/// What a channel answers: 0-3 are the controller ports, and 4 is the cartridge.
fn answer(
    channel: usize,
    command: &[u8],
    pads: &[Option<Pad>; 4],
    slots: &mut [Slot; 4],
    save: &mut Save,
) -> Option<Vec<u8>> {
    if channel == 4 {
        return save.answer(command);
    }
    let (pad, slot) = ((*pads.get(channel)?)?, slots.get_mut(channel)?);
    match *command {
        // What it is: a controller, and whether there is something in its slot.
        [0 | 0xFF, ..] => Some(vec![5, 0, slot.status()]),
        [1, ..] => {
            let [high, low] = pad.buttons.to_be_bytes();
            Some(vec![high, low, pad.stick.0 as u8, pad.stick.1 as u8])
        }
        [2, high, low, ..] => Some(slot.read(high, low)),
        [3, high, low, ref bytes @ ..] => Some(slot.write(high, low, bytes.first_chunk()?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUTTONS: &[u8] = &[1, 4, 1];

    fn milliseconds(packets: &[&[u8]], pads: usize) -> f64 {
        let mut pif = [0; 64];
        let mut at = 0;
        for packet in packets {
            pif[at..at + packet.len()].copy_from_slice(packet);
            // Room for the answer.
            at += packet.len() + packet[1] as usize;
        }
        pif[at] = 0xFE;
        let pads = std::array::from_fn(|n| (n < pads).then(Pad::default));
        let time = run(&mut pif, &pads, &mut [0, 1, 2, 3].map(Slot::new), &mut Save::new(&[0; 64]));
        time as f64 / 93_750.0
    }

    #[test]
    fn talking_takes_its_time() {
        let near = |a: f64, b: f64| (a - b).abs() < 0.001;
        // Four controllers' buttons, and those of one with nobody at the other ports.
        assert!(near(milliseconds(&[BUTTONS; 4], 4), 0.89));
        assert!(near(milliseconds(&[BUTTONS; 4], 1), 0.506));
        // 32 bytes of what is in the slot.
        assert!(near(milliseconds(&[&[3, 33, 2, 0xC0, 0]], 1), 1.2145));
        // What it is has three bytes, however many are asked for.
        assert!(near(milliseconds(&[&[1, 33, 0]], 1), 0.1905));
        assert_eq!(milliseconds(&[], 1), 0.0);
    }
}
