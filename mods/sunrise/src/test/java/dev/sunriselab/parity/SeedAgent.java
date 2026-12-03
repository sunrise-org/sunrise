package dev.sunriselab.parity;

import java.lang.classfile.ClassFile;
import java.lang.classfile.CodeModel;
import java.lang.classfile.instruction.InvokeInstruction;
import java.lang.classfile.MethodModel;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.security.ProtectionDomain;

// Pins the source of new random seeds for parity oracles.
public final class SeedAgent {
    private static final String SERVER_LEVEL = "net/minecraft/server/level/ServerLevel";
    private static final String ENTITY_CALLBACKS = SERVER_LEVEL + "$EntityCallbacks";
    private static final ClassDesc ENTITY = ClassDesc.of("net.minecraft.world.entity.Entity");
    private static final ClassDesc RECORDER = ClassDesc.of("dev.sunriselab.parity.StateTranscript");
    private static final MethodTypeDesc ONE_ENTITY = MethodTypeDesc.of(ConstantDescs.CD_void, ENTITY);
    private static final MethodTypeDesc TWO_ENTITIES = MethodTypeDesc.of(ConstantDescs.CD_void, ENTITY, ENTITY);

    private static final String TARGET = "net/minecraft/world/level/levelgen/RandomSupport";
    // RandomSupport.SEED_UNIQUIFIER's start and step.
    private static final ThreadLocal<long[]> UNIQUIFIER = ThreadLocal.withInitial(() -> new long[] {8682522807148012L});
    private static final long STEP = 1181783497276652981L;
    private static volatile boolean installed;

    private static final String NO_PROBES = "no-state-transcript-probes";
    // A dedicated server's console takes `seed-sync U E S`, the command harness's `sync_randoms` (Sunrise's
    // dedicated console has it as `digest-sync`).
    private static final String CONSOLE_SYNC = "console-sync";
    private static final String DEDICATED_SERVER = "net/minecraft/server/dedicated/DedicatedServer";
    private static final String CONSOLE_COMMAND = "seed-sync";
    private static boolean transcriptReady;

    public static void premain(String options, Instrumentation instrumentation) throws ClassNotFoundException {
        java.util.Set<String> given = new java.util.HashSet<>();
        for (String option : options == null || options.isEmpty() ? new String[0] : options.split(",")) {
            if (!NO_PROBES.equals(option) && !CONSOLE_SYNC.equals(option)) {
                throw new IllegalArgumentException("Unknown SeedAgent option: " + option);
            }
            given.add(option);
        }
        boolean transcript = System.getProperty("sunrise.stateTranscript") != null;
        boolean probes = transcript && !given.contains(NO_PROBES);
        boolean consoleSync = given.contains(CONSOLE_SYNC);
        ClassLoader oracleLoader = SeedAgent.class.getClassLoader();
        boolean[] probeClasses = {false, false};
        instrumentation.addTransformer(new ClassFileTransformer() {
            @Override
            public byte[] transform(ClassLoader loader, String name, Class<?> redefined, ProtectionDomain domain, byte[] bytes) {
                try {
                    if (TARGET.equals(name)) return rewrite(bytes);
                    if (consoleSync && DEDICATED_SERVER.equals(name)) return rewriteConsole(bytes);
                    if (probes && loader == oracleLoader && SERVER_LEVEL.equals(name)) {
                        byte[] rewritten = rewriteProbes(bytes, Probe.ROOT, Probe.PASSENGER);
                        probeClasses[0] = true;
                        return rewritten;
                    }
                    if (probes && loader == oracleLoader && ENTITY_CALLBACKS.equals(name)) {
                        byte[] rewritten = rewriteProbes(bytes, Probe.DEPARTURE);
                        probeClasses[1] = true;
                        return rewritten;
                    }
                    return null;
                } catch (Throwable error) {
                    // The JVM ignores a transformer's exceptions, so halt before running with missing probes.
                    error.printStackTrace();
                    Runtime.getRuntime().halt(3);
                    return null;
                }
            }
        });
        if (probes) {
            Class.forName(SERVER_LEVEL.replace('/', '.'), false, oracleLoader);
            Class.forName(ENTITY_CALLBACKS.replace('/', '.'), false, oracleLoader);
            if (!probeClasses[0] || !probeClasses[1]) {
                throw new IllegalStateException("Transcript probe classes were not rewritten");
            }
        }
        transcriptReady = transcript;
    }

    public static void requireTranscriptAgent() {
        if (!transcriptReady) {
            throw new IllegalStateException("State transcript needs -javaagent and -Dsunrise.stateTranscript");
        }
    }

    private enum Probe {
        ROOT("tickNonPassenger", ONE_ENTITY, EntityCall.ENTITY, "recordRoot"),
        PASSENGER("tickPassenger", TWO_ENTITIES, EntityCall.ENTITY, "recordPassenger"),
        DEPARTURE("onTickingEnd", ONE_ENTITY, EntityCall.TICK_LIST, "recordDeparture");

        final String method;
        final MethodTypeDesc signature;
        final EntityCall call;
        final String recorder;

        Probe(String method, MethodTypeDesc signature, EntityCall call, String recorder) {
            this.method = method;
            this.signature = signature;
            this.call = call;
            this.recorder = recorder;
        }

        boolean matches(MethodModel model) {
            return model.methodName().equalsString(method) && model.methodType().equalsString(signature.descriptorString());
        }
    }

    private enum EntityCall {
        ENTITY("net/minecraft/world/entity/Entity", "commonTick", "()V"),
        TICK_LIST("net/minecraft/world/level/entity/EntityTickList", "remove", ONE_ENTITY.descriptorString());

        final String owner;
        final String name;
        final String descriptor;

        EntityCall(String owner, String name, String descriptor) {
            this.owner = owner;
            this.name = name;
            this.descriptor = descriptor;
        }

        boolean matches(InvokeInstruction instruction) {
            return instruction.owner().name().equalsString(owner) && instruction.name().equalsString(name)
                && instruction.type().equalsString(descriptor);
        }
    }

    private static byte[] rewriteProbes(byte[] bytes, Probe... probes) {
        ClassFile files = ClassFile.of();
        int[] inserted = new int[probes.length];
        byte[] rewritten = files.transformClass(files.parse(bytes), (builder, element) -> {
            if (element instanceof MethodModel method) {
                for (int i = 0; i < probes.length; i++) {
                    Probe probe = probes[i];
                    if (!probe.matches(method)) continue;
                    int index = i;
                    builder.transformMethod(method, (target, part) -> {
                        if (part instanceof CodeModel code) {
                            target.transformCode(code, (body, instruction) -> {
                                if (instruction instanceof InvokeInstruction invoke && probe.call.matches(invoke)) {
                                    body.aload(1);
                                    if (probe == Probe.PASSENGER) body.aload(2);
                                    body.invokestatic(RECORDER, probe.recorder, probe.signature);
                                    inserted[index]++;
                                }
                                body.with(instruction);
                            });
                        } else {
                            target.with(part);
                        }
                    });
                    return;
                }
            }
            builder.with(element);
        });
        for (int i = 0; i < probes.length; i++) {
            if (inserted[i] != 1) {
                throw new IllegalStateException("Expected one transcript probe in " + probes[i].method + ", inserted " + inserted[i]);
            }
        }
        return rewritten;
    }

    private static byte[] rewrite(byte[] bytes) {
        ClassFile files = ClassFile.of();
        boolean[] found = {false};
        byte[] rewritten = files.transformClass(files.parse(bytes), (builder, element) -> {
            if (element instanceof MethodModel method && method.methodName().equalsString("generateUniqueSeed")
                    && method.methodType().equalsString("()J")) {
                found[0] = true;
                builder.withMethodBody(method.methodName(), method.methodType(), method.flags().flagsMask(), code -> code
                    .invokestatic(ClassDesc.of(SeedAgent.class.getName()), "nextSeed", MethodTypeDesc.of(ConstantDescs.CD_long))
                    .lreturn());
            } else {
                builder.with(element);
            }
        });
        if (!found[0]) {
            throw new IllegalStateException("RandomSupport has no generateUniqueSeed()J");
        }
        installed = true;
        return rewritten;
    }

    /**
     * In `DedicatedServer.handleConsoleInputs`, which runs the console's lines on the server thread in the order they
     * came, each line goes to {@link #consoleCommand} instead of `Commands.performPrefixedCommand`.
     */
    private static byte[] rewriteConsole(byte[] bytes) {
        ClassFile files = ClassFile.of();
        int[] replaced = {0};
        byte[] rewritten = files.transformClass(files.parse(bytes), (builder, element) -> {
            if (element instanceof MethodModel method && method.methodName().equalsString("handleConsoleInputs")
                    && method.methodType().equalsString("()V")) {
                builder.transformMethod(method, (target, part) -> {
                    if (part instanceof CodeModel code) {
                        target.transformCode(code, (body, instruction) -> {
                            if (instruction instanceof InvokeInstruction invoke
                                    && invoke.name().equalsString("performPrefixedCommand")
                                    && invoke.typeSymbol().parameterCount() == 2
                                    && invoke.typeSymbol().returnType().equals(ConstantDescs.CD_void)) {
                                body.invokestatic(ClassDesc.of(SeedAgent.class.getName()), "consoleCommand",
                                    MethodTypeDesc.of(ConstantDescs.CD_void, ConstantDescs.CD_Object,
                                        ConstantDescs.CD_Object, ConstantDescs.CD_String));
                                replaced[0]++;
                            } else {
                                body.with(instruction);
                            }
                        });
                    } else {
                        target.with(part);
                    }
                });
            } else {
                builder.with(element);
            }
        });
        if (replaced[0] != 1) {
            throw new IllegalStateException("Expected one performPrefixedCommand call in handleConsoleInputs, found " + replaced[0]);
        }
        return rewritten;
    }

    /**
     * A console line: `seed-sync U E S` sets the server thread's uniquifier to U, `ServerLevel.ENTITY_COUNTER` to E
     * (the next entity is E + 1) and the Overworld's random to seed S, then prints `seed-sync done` (or
     * `seed-sync failed: why`); any other line runs as the console's command.
     */
    public static void consoleCommand(Object commands, Object source, String line) throws Throwable {
        if (!line.equals(CONSOLE_COMMAND) && !line.startsWith(CONSOLE_COMMAND + " ")) {
            java.lang.reflect.Method perform = null;
            for (java.lang.reflect.Method m : commands.getClass().getMethods()) {
                if (m.getName().equals("performPrefixedCommand") && m.getParameterCount() == 2
                        && m.getParameterTypes()[1] == String.class && m.getParameterTypes()[0].isInstance(source)) {
                    perform = m;
                }
            }
            if (perform == null) throw new IllegalStateException("Commands has no performPrefixedCommand(source, String)");
            try {
                perform.invoke(commands, source, line);
            } catch (java.lang.reflect.InvocationTargetException e) {
                throw e.getCause();
            }
            return;
        }
        try {
            String[] w = line.trim().split("\\s+");
            if (w.length != 4) throw new IllegalArgumentException("usage: seed-sync UNIQUIFIER ENTITY_ID LEVEL_SEED");
            ClassLoader loader = source.getClass().getClassLoader();
            setUniquifier(Long.parseLong(w[1]));
            java.lang.reflect.Field counter = Class.forName("net.minecraft.server.level.ServerLevel", false, loader)
                .getDeclaredField("ENTITY_COUNTER");
            counter.setAccessible(true);
            ((java.util.concurrent.atomic.AtomicInteger) counter.get(null)).set(Integer.parseInt(w[2]));
            Object server = source.getClass().getMethod("getServer").invoke(source);
            Object overworld = server.getClass().getMethod("overworld").invoke(server);
            Object random = overworld.getClass().getMethod("getRandom").invoke(overworld);
            Class.forName("net.minecraft.util.RandomSource", false, loader).getMethod("setSeed", long.class)
                .invoke(random, Long.parseLong(w[3]));
            System.out.println("seed-sync done");
        } catch (Throwable error) {
            System.out.println("seed-sync failed: " + error);
        }
    }

    public static long nextSeed() {
        long[] uniquifier = UNIQUIFIER.get();
        return uniquifier[0] *= STEP;
    }

    public static void setUniquifier(long value) {
        if (!installed) {
            throw new IllegalStateException("RandomSupport.generateUniqueSeed was not rewritten (no -javaagent?)");
        }
        UNIQUIFIER.get()[0] = value;
    }
}
