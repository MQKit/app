using System;
using System.Linq;
using System.Text;

namespace OfficeWorker
{
    /// <summary>What a plain text file without a byte order mark says.</summary>
    internal static class TextEncoding
    {
        /// <summary>The text, or null when Word should read the file itself (it has a byte order
        /// mark, or it is Chinese, Japanese or Korean, which Word recognizes).</summary>
        public static string Decode(byte[] raw)
        {
            if (raw.Length >= 2 && ((raw[0] == 0xFF && raw[1] == 0xFE) || (raw[0] == 0xFE && raw[1] == 0xFF))) return null;
            if (raw.Length >= 3 && raw[0] == 0xEF && raw[1] == 0xBB && raw[2] == 0xBF) return null;
            if (Array.IndexOf(raw, (byte)0) >= 0) return null; // UTF-16 without a mark
            try { return new UTF8Encoding(false, true).GetString(raw); }
            catch (DecoderFallbackException) { }
            if (raw.Count(b => b >= 0x80) >= 200 && EastAsian(raw)) return null;
            return Guess(raw, Encoding.Default);
        }

        /// <summary>Is every letter above ASCII a valid pair in an East Asian encoding? Other
        /// languages' accented letters are followed by spaces and marks, which no pair has.</summary>
        private static bool EastAsian(byte[] raw)
        {
            foreach (int page in new[] { 932, 936, 949, 950 })
            {
                try { Encoding.GetEncoding(page, EncoderFallback.ExceptionFallback, DecoderFallback.ExceptionFallback).GetString(raw); return true; }
                catch (DecoderFallbackException) { }
            }
            return false;
        }

        /// <summary>Text saved by an older Windows program: in this PC's encoding, unless its
        /// letters say otherwise.</summary>
        internal static string Guess(byte[] raw, Encoding own)
        {
            string text = own.GetString(raw);
            if (own.CodePage != 1252 && own.CodePage != 65001) return text;
            // Whole words of letters above ASCII: Cyrillic. Western words have one or two.
            int high = raw.Count(b => b >= 0xC0), inRuns = 0, run = 0;
            foreach (byte b in raw.Concat(new byte[] { 0 }))
            {
                if (b >= 0xC0) { run++; continue; }
                if (run >= 3) inRuns += run;
                run = 0;
            }
            if (inRuns * 10 >= high * 6 && inRuns > 0) return Encoding.GetEncoding(1251).GetString(raw);
            string western = Encoding.GetEncoding(1252).GetString(raw);
            if (LooksCentral(western)) return Encoding.GetEncoding(1250).GetString(raw);
            return own.CodePage == 65001 ? western : text;
        }

        /// <summary>Central European text read as Western has "º" for "ş", "þ" for "ţ" and "ã" for
        /// "ă": signs that Western languages don't have inside words, or not beside "î".</summary>
        private static bool LooksCentral(string s)
        {
            bool icelandic = s.IndexOfAny(new[] { '\u00F0', '\u00D0', '\u00E6', '\u00C6' }) >= 0;
            bool tilde = s.IndexOf('\u00E3') >= 0, circumflex = s.IndexOf('\u00EE') >= 0 || s.IndexOf('\u00CE') >= 0;
            if (tilde && circumflex) return true;
            for (int i = 0; i < s.Length; i++)
            {
                bool before = i > 0 && char.IsLetter(s[i - 1]), after = i + 1 < s.Length && char.IsLower(s[i + 1]);
                if ((s[i] == '\u00BA' || s[i] == '\u00AA') && after) return true;
                if ((s[i] == '\u00FE' || s[i] == '\u00DE') && (before || after) && !icelandic) return true;
            }
            return false;
        }
    }
}
