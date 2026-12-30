package dev.virtualtablet.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class InputMapperTest {
    @Test
    fun contentRectAspectFitsInsideView() {
        val rect = InputMapper.contentRect(1280, 800, 1920, 1080)
        assertNotNull(rect)
        rect!!
        assertEquals(1280.0, rect.width, 0.001)
        assertEquals(720.0, rect.height, 0.001)
        assertEquals(0.0, rect.left, 0.001)
        assertEquals(40.0, rect.top, 0.001)
        assertTrue(rect.contains(640.0, 400.0))
        assertFalse(rect.contains(640.0, 10.0))
    }

    @Test
    fun contentRectRejectsInvalidGeometry() {
        assertNull(InputMapper.contentRect(0, 800, 1920, 1080))
        assertNull(InputMapper.contentRect(1280, 800, 0, 1080))
    }

    @Test
    fun normalizeClampsToContentRect() {
        val rect = ContentRect(100.0, 50.0, 400.0, 200.0)
        val center = InputMapper.normalizeClamped(300.0, 150.0, rect)
        assertEquals(0.5, center.x, 1e-9)
        assertEquals(0.5, center.y, 1e-9)
        val clamped = InputMapper.normalizeClamped(-50.0, 999.0, rect)
        assertEquals(0.0, clamped.x, 1e-9)
        assertEquals(1.0, clamped.y, 1e-9)
    }

    @Test
    fun tiltFromAxesUsesOrientation() {
        val right = InputMapper.tiltFromAxes(Math.toRadians(30.0), Math.PI / 2.0)
        assertEquals(30.0, right.x, 0.001)
        assertEquals(0.0, right.y, 0.001)
        val down = InputMapper.tiltFromAxes(Math.toRadians(30.0), Math.PI)
        assertEquals(0.0, down.x, 0.001)
        assertEquals(30.0, down.y, 0.001)
        val clamped = InputMapper.tiltFromAxes(Math.toRadians(150.0), Math.PI / 2.0)
        assertEquals(90.0, clamped.x, 0.001)
    }

    @Test
    fun inputGrantIncludesKeyboardCapability() {
        val grant = InputGrant(
            version = 1,
            touch = true,
            pen = true,
            eraser = false,
            maxContacts = 10,
            keyboard = true
        )
        assertTrue(grant.hasKeyboard)
        assertTrue(grant.hasAnyInput)
        assertTrue(grant.summary().contains("keyboard=on"))

        val keyboardOnly = InputGrant(
            version = 1,
            touch = false,
            pen = false,
            eraser = false,
            maxContacts = 10,
            keyboard = true
        )
        assertFalse(keyboardOnly.hasAnyTool)
        assertTrue(keyboardOnly.hasKeyboard)
        assertTrue(keyboardOnly.hasAnyInput)
    }
}
