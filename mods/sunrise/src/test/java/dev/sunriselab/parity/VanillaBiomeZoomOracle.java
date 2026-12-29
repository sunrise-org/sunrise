package dev.sunriselab.parity;
import java.io.*;
import java.util.StringJoiner;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import net.minecraft.core.BlockPos;
import net.minecraft.world.level.biome.BiomeManager;

/** Original transport; actual biome manager selects coordinates for a traced resolver. */
public final class VanillaBiomeZoomOracle {
    private static net.minecraft.core.IdMapper<net.minecraft.core.Holder<net.minecraft.world.level.biome.Biome>> ids;
    private static net.minecraft.world.level.chunk.PalettedContainerFactory factory;
    private static void prepare() {
        net.minecraft.SharedConstants.tryDetectVersion();net.minecraft.server.Bootstrap.bootStrap();
        ids=new net.minecraft.core.IdMapper<>();
        for(int i=0;i<512;i++)ids.add(net.minecraft.core.Holder.Reference.createStandAlone(new net.minecraft.core.HolderOwner<net.minecraft.world.level.biome.Biome>(){},net.minecraft.resources.ResourceKey.create(net.minecraft.core.registries.Registries.BIOME,net.minecraft.resources.Identifier.parse("sunrise:biome_"+i))));
        factory=new net.minecraft.world.level.chunk.PalettedContainerFactory(net.minecraft.world.level.chunk.Strategy.createForBlockStates(net.minecraft.world.level.block.Block.BLOCK_STATE_REGISTRY),net.minecraft.world.level.block.Blocks.AIR.defaultBlockState(),null,ids.byId(0),net.minecraft.world.level.chunk.Strategy.createForNoiseBiomes(ids),null,net.minecraft.world.level.chunk.Strategy.createForBiomes(ids),null);
    }
    /** A whole chunk through the real CachedChunkBiomeResolver: each section's width, palette and blocks. */
    private static void upscale(String[] v,PrintWriter out) {
        if(factory==null)prepare();
        long seed=Long.parseLong(v[1]);int cx=Integer.parseInt(v[2]),cz=Integer.parseInt(v[3]),bottom=Integer.parseInt(v[4]),sections=Integer.parseInt(v[5]),salt=Integer.parseInt(v[6]),count=Integer.parseInt(v[7]),shift=Integer.parseInt(v[8]);
        var chunk=new net.minecraft.world.level.chunk.ProtoChunk(new net.minecraft.world.level.ChunkPos(cx,cz),net.minecraft.world.level.chunk.UpgradeData.EMPTY,net.minecraft.world.level.LevelHeightAccessor.create(bottom*16,sections*16),factory,null);
        net.minecraft.world.level.biome.NoiseBiomeResolver noise=(x,y,z)->{int inside=Math.clamp(y,bottom*4,(bottom+sections)*4-1);return ids.byId(Math.floorMod((x>>shift)*31+(inside>>shift)*7+(z>>shift)*17+salt,count));};
        chunk.fillBiomes(new net.minecraft.world.level.biome.CachedChunkBiomeResolver(chunk,noise,seed));
        out.println("u "+cx+" "+cz);
        for(int i=0;i<sections;i++) {
            var biomes=chunk.getSection(i).getBiomes();var buffer=new net.minecraft.network.FriendlyByteBuf(io.netty.buffer.Unpooled.buffer());biomes.write(buffer);
            int bits=buffer.readByte(),entries=bits==0?1:buffer.readVarInt();var palette=new StringJoiner(",");
            for(int k=0;k<entries;k++)palette.add(Integer.toString(buffer.readVarInt()));
            var runs=new StringJoiner(",");int last=-1,length=0;
            for(int index=0;index<4096;index++) {
                int id=ids.getId(biomes.get(index&15,index>>8,index>>4&15));
                if(id!=last){if(length>0)runs.add(last+"*"+length);last=id;length=0;}
                length++;
            }
            runs.add(last+"*"+length);out.println("section "+i+" "+biomes.bitsPerEntry()+" "+palette+" "+runs);
        }
    }
    public static void main(String[] args) throws Exception {
        Path dir=Path.of(args[1]);
        try(var out=new PrintWriter(Files.newBufferedWriter(dir.resolve(args[0]+".txt"),StandardCharsets.UTF_8))) {
            for(String line:Files.readAllLines(dir.resolve("inputs.txt"))) {
                var v=line.split(" ");
                switch(v[0]) {
                    case "s" -> out.println("s "+BiomeManager.obfuscateSeed(Long.parseLong(v[1])));
                    case "b" -> {
                        out.print("b");
                        var manager=new BiomeManager((x,y,z)->{out.print(" "+x+" "+y+" "+z);return null;},Long.parseLong(v[1]));
                        var pos=new BlockPos(Integer.parseInt(v[2]),Integer.parseInt(v[3]),Integer.parseInt(v[4]));
                        manager.getBiome(pos.getX(),pos.getY(),pos.getZ());
                        out.println();
                    }
                    case "u" -> upscale(v,out);
                    default -> throw new IllegalArgumentException("unknown fixture operation");
                }
            }
        }
    }
}
