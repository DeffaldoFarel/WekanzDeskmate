package id.wekanz.deskmate

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class MainActivity : FlutterActivity() {
    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // Small storage bridge: `filesDir` gives the Rust side a writable
        // app-private directory (config.toml); `identitySeed` returns the
        // 32-byte Ed25519 seed after unwrapping it with an Android Keystore
        // AES key — the seed is never stored as plaintext on disk.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "deskmate/storage")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "filesDir" -> result.success(filesDir.absolutePath)
                    "identitySeed" -> {
                        try {
                            result.success(toHex(loadSeed()))
                        } catch (e: Exception) {
                            result.error("IDENTITY", e.message ?: e.javaClass.simpleName, null)
                        }
                    }
                    else -> result.notImplemented()
                }
            }
        // H.264 decoder: MediaCodec into a Flutter Texture (ADR-0009).
        val video = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "deskmate/video")
        video.setMethodCallHandler(VideoDecoder(flutterEngine.renderer, video))
    }

    /**
     * Return the 32-byte identity seed. Order:
     * 1. decrypt `identity.key.enc` with the Keystore key,
     * 2. migrate a legacy plaintext `identity.key` (encrypt, then delete it),
     * 3. first run: generate 32 random bytes and encrypt them.
     */
    private fun loadSeed(): ByteArray {
        val enc = File(filesDir, ENC_FILE)
        if (enc.exists()) {
            val raw = enc.readBytes()
            check(raw.size >= HEADER + IV_LEN + 1) { "identity keystore file is corrupt" }
            check(raw[0] == VERSION) { "unsupported identity file version" }
            val iv = raw.copyOfRange(HEADER, HEADER + IV_LEN)
            val ct = raw.copyOfRange(HEADER + IV_LEN, raw.size)
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, keystoreKey(), GCMParameterSpec(TAG_BITS, iv))
            val seed = cipher.doFinal(ct)
            check(seed.size == SEED_LEN) { "identity seed has the wrong size" }
            return seed
        }
        val legacy = File(filesDir, LEGACY_FILE)
        val seed = if (legacy.exists()) parseLegacy(legacy) else randomSeed()
        store(seed)
        // The plaintext file is replaced by the Keystore-wrapped copy.
        legacy.delete()
        return seed
    }

    private fun randomSeed(): ByteArray =
        ByteArray(SEED_LEN).also { SecureRandom().nextBytes(it) }

    private fun store(seed: ByteArray) {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, keystoreKey())
        val iv = cipher.iv
        check(iv.size == IV_LEN) { "unexpected GCM IV size ${iv.size}" }
        val ct = cipher.doFinal(seed)
        val blob = ByteArray(HEADER + IV_LEN + ct.size)
        blob[0] = VERSION
        System.arraycopy(iv, 0, blob, HEADER, IV_LEN)
        System.arraycopy(ct, 0, blob, HEADER + IV_LEN, ct.size)
        val tmp = File(filesDir, "$ENC_FILE.tmp")
        tmp.writeBytes(blob)
        val enc = File(filesDir, ENC_FILE)
        if (enc.exists()) enc.delete()
        check(tmp.renameTo(enc)) { "could not write the identity file" }
    }

    /** AES-256-GCM key inside AndroidKeyStore (generated once, never leaves). */
    private fun keystoreKey(): SecretKey {
        val store = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (store.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        gen.init(
            KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    private fun parseLegacy(file: File): ByteArray {
        val lines = file.readLines().map { it.trim() }.filter { it.isNotEmpty() }
        check(lines.size == 2 && lines[0] == LEGACY_HEADER) { "legacy identity file is corrupt" }
        return fromHex(lines[1])
    }

    private fun toHex(bytes: ByteArray): String {
        val out = StringBuilder(bytes.size * 2)
        for (b in bytes) {
            out.append(String.format("%02x", b))
        }
        return out.toString()
    }

    private fun fromHex(text: String): ByteArray {
        check(text.length == SEED_LEN * 2) { "identity seed must be 64 hex characters" }
        return ByteArray(SEED_LEN) { i ->
            text.substring(i * 2, i * 2 + 2).toInt(16).toByte()
        }
    }

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "deskmate_identity_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val TAG_BITS = 128
        private const val IV_LEN = 12
        private const val SEED_LEN = 32
        private const val HEADER = 1
        private const val VERSION: Byte = 1
        private const val ENC_FILE = "identity.key.enc"
        private const val LEGACY_FILE = "identity.key"
        private const val LEGACY_HEADER = "deskmate-identity-v1"
    }
}
