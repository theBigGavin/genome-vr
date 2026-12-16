package com.thebiggavin.genome

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NodeRegistryTest {
    private val mini = NodeProfile.initial.copy(frpsHost = "frps.test")
    private val office = NodeProfile(
        id = "office",
        name = "办公室",
        frpsHost = "frps.test",
        frpsPort = 7000,
        serverName = "genome-office",
        visitorPort = 28081,
    )

    @Test
    fun registryPersistsMultipleProfilesAndExplicitSelection() {
        val empty = NodeRegistry()
        assertTrue(empty.profiles.isEmpty())
        assertNull(empty.selectedProfile)

        var registry = empty.upsert(mini).upsert(office)
        assertEquals(office, registry.selectedProfile)
        registry = registry.select(mini.id)
        assertEquals(mini, registry.selectedProfile)
        assertEquals(registry, registry.select("missing"))

        val restored = GenomeJson.decodeFromString(
            NodeRegistry.serializer(),
            GenomeJson.encodeToString(NodeRegistry.serializer(), registry),
        )
        assertEquals(listOf(mini, office), restored.profiles)
        assertEquals(mini, restored.selectedProfile)
    }

    @Test
    fun registryRejectsSharedServerNamesAndVisitorPorts() {
        val registry = NodeRegistry().upsert(mini)
        val portConflict = office.copy(visitorPort = mini.visitorPort)
        val nameConflict = office.copy(serverName = mini.serverName)
        assertTrue(runCatching { registry.upsert(portConflict) }.isFailure)
        assertTrue(runCatching { registry.upsert(nameConflict) }.isFailure)
    }
}
