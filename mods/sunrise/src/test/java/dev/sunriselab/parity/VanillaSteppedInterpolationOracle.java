package dev.sunriselab.parity;

import com.mojang.authlib.GameProfile;
import java.io.PrintWriter;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.player.RemotePlayer;
import net.minecraft.core.BlockPos;
import net.minecraft.core.RegistryAccess;
import net.minecraft.world.TickRateManager;
import net.minecraft.world.entity.AbstractInterpolationHandler;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.InterpolationHandler;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.PositionPath;
import net.minecraft.world.entity.PositionStep;
import net.minecraft.world.entity.SteppedInterpolationHandler;
import net.minecraft.world.entity.animal.pig.Pig;
import net.minecraft.world.entity.monster.Shulker;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.border.WorldBorder;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.phys.shapes.VoxelShape;

/** A real pig, shulker or {@code RemotePlayer} with its real handler, replaying the probe's events (stepped_interpolation_fixture.rs reads the same format) and writing its pose and motion after each. */
public final class VanillaSteppedInterpolationOracle {
    /** Set when the handler starts walking to a packet ({@code onInterpolationStart}). */
    static boolean started;

    /** Thrown where the tick's motion is done, to stop {@code aiStep} there. */
    static final class Finished extends RuntimeException {
        Finished() {
            super(null, null, false, false);
        }
    }

    static final class EmptyLevel extends ClientLevel {
        private int nextEntityId;
        private WorldBorder border;

        EmptyLevel() {
            super(null, null, null, null, 0, 0, null, false, 0L, 0);
        }

        @Override public int getNextEntityId() { return nextEntityId++; }
        @Override public RegistryAccess registryAccess() { return ParityData.access; }
        @Override public BlockState getBlockState(BlockPos pos) { return Blocks.AIR.defaultBlockState(); }
        @Override public FluidState getFluidState(BlockPos pos) { return Fluids.EMPTY.defaultFluidState(); }
        @Override public BlockGetter getChunkForCollisions(int x, int z) { return null; }
        @Override public WorldBorder getWorldBorder() { return border; }
        @Override public List<VoxelShape> getEntityCollisions(Entity entity, AABB bounds) { return List.of(); }
    }

    static final class Mob extends Pig {
        Mob(ClientLevel level) {
            super(EntityTypes.PIG, level);
        }

        @Override
        public void onInterpolationStart(InterpolationHandler interpolation) {
            started = true;
        }

        // No rider controls it, so this client doesn't simulate its movement.
        @Override
        public LivingEntity getControllingPassenger() {
            return null;
        }

        // LivingEntity.aiStep throws here, once its motion has been applied.
        @Override
        protected void applyInput() {
            throw new Finished();
        }
    }

    static final class Player extends RemotePlayer {
        Player(ClientLevel level) {
            super(level, new GameProfile(new UUID(0, 1), "InterpolationFixture"));
        }

        @Override
        public void onInterpolationStart(InterpolationHandler interpolation) {
            started = true;
        }

        // RemotePlayer.aiStep throws here, once its motion lerp has been applied.
        @Override
        protected void updateBob() {
            throw new Finished();
        }
    }

    static final class ClosedShulker extends Shulker {
        ClosedShulker(ClientLevel level) {
            super(EntityTypes.SHULKER, level);
        }

        @Override
        protected void applyInput() {
            throw new Finished();
        }
    }

    private static Field field(Class<?> owner, String name) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        return f;
    }

    private static String hex(double v) {
        return Long.toHexString(Double.doubleToRawLongBits(v));
    }

    private static String hex(float v) {
        return Integer.toHexString(Float.floatToRawIntBits(v));
    }

    public static void main(String[] args) throws Exception {
        ParityData.init();
        Class<?> u = Class.forName("sun.misc.Unsafe");
        Object unsafe = field(u, "theUnsafe").get(null);
        var allocate = u.getMethod("allocateInstance", Class.class);
        EmptyLevel level = (EmptyLevel) allocate.invoke(unsafe, EmptyLevel.class);
        level.border = new WorldBorder();
        field(Level.class, "isClientSide").setBoolean(level, true);
        field(ClientLevel.class, "tickRateManager").set(level, new TickRateManager());
        Constructor<SteppedInterpolationHandler> handler = SteppedInterpolationHandler.class.getDeclaredConstructor(Entity.class);
        handler.setAccessible(true);
        Field interpolationSteps = field(AbstractInterpolationHandler.class, "interpolationSteps");
        Field interpolation = field(Entity.class, "interpolationHandler");
        Field yRot = field(Entity.class, "yRot");
        Field xRot = field(Entity.class, "xRot");

        Entity entity = null;
        int steps = 0;
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(Path.of(args[1])))) {
            for (String line : Files.readAllLines(Path.of(args[0]))) {
                String[] f = line.trim().split(" ");
                int i = 1;
                String what;
                switch (f[0]) {
                    case "case" -> {
                        boolean shulker = f.length > 7 && f[7].equals("shulker");
                        boolean player = f.length > 7 && f[7].equals("P");
                        entity = shulker ? new ClosedShulker(level) : player ? new Player(level) : new Mob(level);
                        entity.setPos(Double.parseDouble(f[2]), Double.parseDouble(f[3]), Double.parseDouble(f[4]));
                        yRot.setFloat(entity, Float.parseFloat(f[5]));
                        xRot.setFloat(entity, Float.parseFloat(f[6]));
                        if (shulker) {
                            // Shulker.createInterpolationHandler: moves fall through to setRot.
                            steps = 0;
                            interpolation.set(entity, InterpolationHandler.NO_OP);
                        } else {
                            steps = Integer.parseInt(f[1]);
                            SteppedInterpolationHandler h = handler.newInstance(entity);
                            interpolationSteps.setInt(h, steps);
                            interpolation.set(entity, h);
                        }
                        what = "c";
                    }
                    case "move" -> {
                        PositionPath path = null;
                        switch (f[i++]) {
                            case "L" -> {
                                path = PositionPath.of(new Vec3(Double.parseDouble(f[i]), Double.parseDouble(f[i + 1]), Double.parseDouble(f[i + 2])));
                                i += 3;
                            }
                            case "S" -> {
                                int n = Integer.parseInt(f[i++]);
                                List<PositionStep> list = new ArrayList<>();
                                for (int k = 0; k < n; k++) {
                                    list.add(new PositionStep(new Vec3(Double.parseDouble(f[i]), Double.parseDouble(f[i + 1]), Double.parseDouble(f[i + 2])), Integer.parseInt(f[i + 3])));
                                    i += 4;
                                }
                                path = PositionPath.stepped(List.copyOf(list));
                            }
                            default -> {
                            }
                        }
                        boolean hasRotation = f[i].equals("R");
                        float y = hasRotation ? Float.parseFloat(f[i + 1]) : 0;
                        float x = hasRotation ? Float.parseFloat(f[i + 2]) : 0;
                        started = false;
                        entity.moveOrInterpolateTo(path, y, x, hasRotation);
                        what = steps == 0 ? "s" : started ? "i" : "k";
                    }
                    case "motion" -> {
                        entity.lerpMotion(new Vec3(Double.parseDouble(f[1]), Double.parseDouble(f[2]), Double.parseDouble(f[3])));
                        what = "m";
                    }
                    case "sync" -> {
                        // handleEntityPositionSync on a distant or non-ticking entity: snapTo keeps the packet's angles and resets the previous pose.
                        entity.snapTo(new Vec3(Double.parseDouble(f[1]), Double.parseDouble(f[2]), Double.parseDouble(f[3])),
                                Float.parseFloat(f[4]), Float.parseFloat(f[5]));
                        what = "y";
                    }
                    case "tick" -> {
                        what = entity.isInterpolating() ? "t" : "n";
                        // Entity.commonTick: setOldPosAndRot, then the step; then LivingEntity.tick runs aiStep's motion.
                        entity.setOldPosAndRot();
                        entity.getInterpolation().interpolate();
                        try {
                            ((LivingEntity) entity).aiStep();
                            throw new AssertionError("aiStep ran past its motion: " + line);
                        } catch (Finished done) {
                        }
                    }
                    default -> throw new IllegalArgumentException(line);
                }
                Vec3 pos = entity.position();
                Vec3 motion = entity.getDeltaMovement();
                out.println(what + " " + hex(pos.x) + " " + hex(pos.y) + " " + hex(pos.z) + " " + hex(entity.getYRot()) + " " + hex(entity.getXRot())
                        + " " + hex(entity.xo) + " " + hex(entity.yo) + " " + hex(entity.zo)
                        + " " + hex(entity.yRotO) + " " + hex(entity.xRotO)
                        + " " + hex(motion.x) + " " + hex(motion.y) + " " + hex(motion.z));
            }
        }
    }
}
