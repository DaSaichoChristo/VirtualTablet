package dev.virtualtablet.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class KeyMapperTest {
    // Android KeyEvent keycodes (compile-time constants).
    private val KEYCODE_0 = 7
    private val KEYCODE_A = 29
    private val KEYCODE_COMMA = 55
    private val KEYCODE_PERIOD = 56
    private val KEYCODE_ALT_LEFT = 57
    private val KEYCODE_ALT_RIGHT = 58
    private val KEYCODE_SHIFT_LEFT = 59
    private val KEYCODE_SHIFT_RIGHT = 60
    private val KEYCODE_TAB = 61
    private val KEYCODE_SPACE = 62
    private val KEYCODE_ENTER = 66
    private val KEYCODE_DEL = 67
    private val KEYCODE_GRAVE = 68
    private val KEYCODE_MINUS = 69
    private val KEYCODE_EQUALS = 70
    private val KEYCODE_LEFT_BRACKET = 71
    private val KEYCODE_RIGHT_BRACKET = 72
    private val KEYCODE_BACKSLASH = 73
    private val KEYCODE_SEMICOLON = 74
    private val KEYCODE_APOSTROPHE = 75
    private val KEYCODE_SLASH = 76
    private val KEYCODE_PAGE_UP = 92
    private val KEYCODE_PAGE_DOWN = 93
    private val KEYCODE_ESCAPE = 111
    private val KEYCODE_FORWARD_DEL = 112
    private val KEYCODE_CTRL_LEFT = 113
    private val KEYCODE_CTRL_RIGHT = 114
    private val KEYCODE_CAPS_LOCK = 115
    private val KEYCODE_META_LEFT = 117
    private val KEYCODE_META_RIGHT = 118
    private val KEYCODE_MOVE_HOME = 122
    private val KEYCODE_MOVE_END = 123
    private val KEYCODE_INSERT = 124
    private val KEYCODE_F1 = 131
    private val KEYCODE_F10 = 140
    private val KEYCODE_F11 = 141
    private val KEYCODE_F12 = 142
    private val KEYCODE_NUMPAD_0 = 144
    private val KEYCODE_NUMPAD_9 = 153
    private val KEYCODE_NUMPAD_DIVIDE = 154
    private val KEYCODE_NUMPAD_ENTER = 160
    private val KEYCODE_DPAD_UP = 19
    private val KEYCODE_DPAD_DOWN = 20
    private val KEYCODE_DPAD_LEFT = 21
    private val KEYCODE_DPAD_RIGHT = 22
    private val KEYCODE_DPAD_CENTER = 23

    @Test
    fun lettersMapToLinuxEvdevAndRoundTrip() {
        val expected = intArrayOf(
            30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50,
            49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44
        )
        for (i in 0 until 26) {
            val android = KEYCODE_A + i
            val evdev = KeyMapper.mapKeyCode(android)
            assertEquals("letter index $i", expected[i], evdev)
            assertEquals("round-trip letter index $i", android, KeyMapper.androidKeyCodeFor(evdev))
        }
        assertEquals(30, KeyMapper.mapKeyCode(KEYCODE_A)) // KEY_A
        assertEquals(44, KeyMapper.mapKeyCode(KEYCODE_A + 25)) // KEY_Z
    }

    @Test
    fun digitsMapToLinuxEvdevAndRoundTrip() {
        val expected = intArrayOf(11, 2, 3, 4, 5, 6, 7, 8, 9, 10)
        for (digit in 0..9) {
            val android = KEYCODE_0 + digit
            val evdev = KeyMapper.mapKeyCode(android)
            assertEquals("digit $digit", expected[digit], evdev)
            assertEquals("round-trip digit $digit", android, KeyMapper.androidKeyCodeFor(evdev))
        }
    }

    @Test
    fun punctuationNavigationAndModifiersMapExactly() {
        val cases = listOf(
            KEYCODE_COMMA to 51,
            KEYCODE_PERIOD to 52,
            KEYCODE_MINUS to 12,
            KEYCODE_EQUALS to 13,
            KEYCODE_LEFT_BRACKET to 26,
            KEYCODE_RIGHT_BRACKET to 27,
            KEYCODE_BACKSLASH to 43,
            KEYCODE_SEMICOLON to 39,
            KEYCODE_APOSTROPHE to 40,
            KEYCODE_GRAVE to 41,
            KEYCODE_SLASH to 53,
            KEYCODE_SPACE to 57,
            KEYCODE_TAB to 15,
            KEYCODE_ENTER to 28,
            KEYCODE_DEL to 14,
            KEYCODE_ESCAPE to 1,
            KEYCODE_FORWARD_DEL to 111,
            KEYCODE_DPAD_UP to 103,
            KEYCODE_DPAD_DOWN to 108,
            KEYCODE_DPAD_LEFT to 105,
            KEYCODE_DPAD_RIGHT to 106,
            KEYCODE_PAGE_UP to 104,
            KEYCODE_PAGE_DOWN to 109,
            KEYCODE_MOVE_HOME to 102,
            KEYCODE_MOVE_END to 107,
            KEYCODE_INSERT to 110,
            KEYCODE_SHIFT_LEFT to 42,
            KEYCODE_SHIFT_RIGHT to 54,
            KEYCODE_CTRL_LEFT to 29,
            KEYCODE_CTRL_RIGHT to 97,
            KEYCODE_ALT_LEFT to 56,
            KEYCODE_ALT_RIGHT to 100,
            KEYCODE_META_LEFT to 125,
            KEYCODE_META_RIGHT to 126,
            KEYCODE_CAPS_LOCK to 58
        )
        for ((android, evdev) in cases) {
            assertEquals("android $android", evdev, KeyMapper.mapKeyCode(android))
            assertEquals("round-trip evdev $evdev", android, KeyMapper.androidKeyCodeFor(evdev))
            assertNotEquals(KeyMapper.EVDEV_NONE, evdev)
        }
    }

    @Test
    fun functionAndNumpadKeysMap() {
        assertEquals(59, KeyMapper.mapKeyCode(KEYCODE_F1))
        assertEquals(68, KeyMapper.mapKeyCode(KEYCODE_F10))
        assertEquals(87, KeyMapper.mapKeyCode(KEYCODE_F11))
        assertEquals(88, KeyMapper.mapKeyCode(KEYCODE_F12))
        assertEquals(KEYCODE_F1, KeyMapper.androidKeyCodeFor(59))

        val numpadExpected = intArrayOf(82, 79, 80, 81, 75, 76, 77, 71, 72, 73)
        for (digit in 0..9) {
            assertEquals(
                "numpad $digit",
                numpadExpected[digit],
                KeyMapper.mapKeyCode(KEYCODE_NUMPAD_0 + digit)
            )
        }
        assertEquals(KEYCODE_NUMPAD_0, KeyMapper.androidKeyCodeFor(82))
        assertEquals(KEYCODE_NUMPAD_9, KeyMapper.androidKeyCodeFor(73))
        assertEquals(98, KeyMapper.mapKeyCode(KEYCODE_NUMPAD_DIVIDE))
        assertEquals(96, KeyMapper.mapKeyCode(KEYCODE_NUMPAD_ENTER))
    }

    @Test
    fun dpadCenterSharesEnterEvdev() {
        assertEquals(28, KeyMapper.mapKeyCode(KEYCODE_DPAD_CENTER))
        assertEquals(28, KeyMapper.mapKeyCode(KEYCODE_ENTER))
    }

    @Test
    fun unknownAndSystemKeycodesReturnSentinel() {
        val unmapped = listOf(
            0,    // KEYCODE_UNKNOWN
            3,    // KEYCODE_HOME (system)
            4,    // KEYCODE_BACK (system)
            24,   // KEYCODE_VOLUME_UP (system)
            25,   // KEYCODE_VOLUME_DOWN (system)
            26,   // KEYCODE_POWER (system)
            77,   // KEYCODE_AT (no safe layout-independent evdev)
            9999,
            -1,
            Int.MIN_VALUE,
            Int.MAX_VALUE
        )
        for (android in unmapped) {
            assertEquals("android $android", KeyMapper.EVDEV_NONE, KeyMapper.mapKeyCode(android))
            assertEquals(-1, KeyMapper.mapKeyCode(android))
        }
        assertEquals(KeyMapper.EVDEV_NONE, KeyMapper.androidKeyCodeFor(0))
        assertEquals(KeyMapper.EVDEV_NONE, KeyMapper.androidKeyCodeFor(-1))
        assertEquals(KeyMapper.EVDEV_NONE, KeyMapper.androidKeyCodeFor(9999))
    }

    @Test
    fun allMappedEvdevCodesAreInProtocolRange() {
        val androidCodes = (0..300) + listOf(-1, 9999)
        for (android in androidCodes) {
            val evdev = KeyMapper.mapKeyCode(android)
            if (evdev != KeyMapper.EVDEV_NONE) {
                assertTrue("evdev $evdev for android $android", evdev in 1..0x2ff)
            }
        }
    }

    @Test
    fun metaStateMapsToProtocolModifiers() {
        assertEquals(emptyList<String>(), KeyMapper.modifiersFromMetaState(0))
        assertEquals(listOf("shift"), KeyMapper.modifiersFromMetaState(0x1))
        assertEquals(listOf("ctrl"), KeyMapper.modifiersFromMetaState(0x1000))
        assertEquals(listOf("alt"), KeyMapper.modifiersFromMetaState(0x2))
        assertEquals(listOf("meta"), KeyMapper.modifiersFromMetaState(0x10000))
        assertEquals(
            listOf("shift", "ctrl", "alt", "meta"),
            KeyMapper.modifiersFromMetaState(0x1 or 0x1000 or 0x2 or 0x10000)
        )
        // Left/right modifier bits and unrelated bits do not duplicate entries.
        assertEquals(
            listOf("shift", "ctrl", "alt", "meta"),
            KeyMapper.modifiersFromMetaState(
                0x1 or 0x40 or 0x1000 or 0x2000 or 0x2 or 0x10 or 0x10000 or 0x20000 or 0x800
            )
        )
    }

    @Test
    fun actionsMapToPhases() {
        assertEquals("down", KeyMapper.phaseForAction(KeyMapper.ACTION_DOWN, 0))
        assertEquals("repeat", KeyMapper.phaseForAction(KeyMapper.ACTION_DOWN, 3))
        assertEquals("up", KeyMapper.phaseForAction(KeyMapper.ACTION_UP, 0))
        assertEquals("repeat", KeyMapper.phaseForAction(KeyMapper.ACTION_MULTIPLE, 0))
        assertNull(KeyMapper.phaseForAction(99, 0))
    }
}
