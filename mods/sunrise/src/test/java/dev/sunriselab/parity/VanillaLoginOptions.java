package dev.sunriselab.parity;

import java.io.DataInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.Objects;
import javax.crypto.Cipher;
import javax.crypto.CipherInputStream;
import javax.crypto.CipherOutputStream;
import net.minecraft.SharedConstants;
import net.minecraft.network.protocol.login.ClientboundKeyPacket;
import net.minecraft.network.protocol.login.ClientboundSetupCompressionPacket;
import net.minecraft.network.protocol.login.ConnectionOptionsPacket;
import net.minecraft.network.protocol.login.ServerboundKeyPacket;
import net.minecraft.util.crypto.PublicPeerInfo;
import net.minecraft.util.crypto.SessionKeyExchange;
import net.minecraft.util.crypto.SessionKeys;
import net.minecraft.util.crypto.StreamCryptoUtils;

/** ClientHandshakePacketListenerImpl's staged login options over a plain socket. */
final class VanillaLoginOptions {
    interface Authenticator {
        void join(String digest) throws Exception;
    }

    private int pendingThreshold;
    private SessionKeys keys;
    private StreamCryptoUtils.IVPair seeds;

    void compression(ClientboundSetupCompressionPacket packet) {
        pendingThreshold = packet.compressionThreshold();
    }

    /** handleKey: derive the session keys, join the session service when asked, and answer with the client's key. */
    ServerboundKeyPacket key(String name, ClientboundKeyPacket packet, Authenticator authenticator) throws Exception {
        var exchange = SessionKeyExchange.createClientSide(name, SharedConstants.getCurrentVersion().protocolVersion(), packet.salt(), packet.shouldAuthenticate());
        keys = exchange.createSessionKeys(new PublicPeerInfo(packet.serverKey(), packet.serverId()));
        byte[] digest = keys.computeIntegrityDigest();
        seeds = new StreamCryptoUtils.IVGenerator(digest).generatePair();
        if (packet.shouldAuthenticate()) authenticator.join(keys.computeKeysAuthenticationDigest());
        return new ServerboundKeyPacket(keys.peerInfo(SessionKeyExchange.DEFAULT_CLIENT_SIDE).publicKey(), digest);
    }

    /** The compression threshold after `options` apply. */
    int threshold(byte options, int current) {
        return ConnectionOptionsPacket.isCompression(options) ? pendingThreshold : current;
    }

    DataInputStream inbound(byte options, InputStream in) throws IOException {
        if (!ConnectionOptionsPacket.isEncryption(options)) return new DataInputStream(in);
        try {
            return new DataInputStream(new CipherInputStream(in, StreamCryptoUtils.getCipher(Cipher.DECRYPT_MODE,
                Objects.requireNonNull(keys, "no session key").inboundStreamKey(SessionKeyExchange.DEFAULT_CLIENT_SIDE), seeds.serverToClient())));
        } catch (net.minecraft.util.crypto.CryptException e) {
            throw new IOException(e);
        }
    }

    OutputStream outbound(byte options, OutputStream out) throws IOException {
        if (!ConnectionOptionsPacket.isEncryption(options)) return out;
        try {
            return new CipherOutputStream(out, StreamCryptoUtils.getCipher(Cipher.ENCRYPT_MODE,
                Objects.requireNonNull(keys, "no session key").outboundStreamKey(SessionKeyExchange.DEFAULT_CLIENT_SIDE), seeds.clientToServer()));
        } catch (net.minecraft.util.crypto.CryptException e) {
            throw new IOException(e);
        }
    }
}
