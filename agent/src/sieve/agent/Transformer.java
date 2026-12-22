package sieve.agent;

import java.lang.instrument.ClassFileTransformer;
import java.net.URL;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.CodeSource;
import java.security.ProtectionDomain;
import java.util.List;
import java.util.Set;
import sieve.agent.asm.AnnotationVisitor;
import sieve.agent.asm.ClassReader;
import sieve.agent.asm.ClassVisitor;
import sieve.agent.asm.ClassWriter;
import sieve.agent.asm.Label;
import sieve.agent.asm.MethodVisitor;
import sieve.agent.asm.Opcodes;
import sieve.agent.asm.TypePath;
import sieve.probe.Probe;

/**
 * Adds a method-entry probe to every method of the project's own classes, and a file probe to
 * the JDK constructors and methods that open files. Uses the vendored ASM (ADR 0003), so it
 * runs on Java 17+; a class file ASM cannot read fails here and keeps the run's records out.
 */
final class Transformer implements ClassFileTransformer {
    private static final String PROBE = "sieve/probe/Probe";
    private static final String HIT = "(I)V";
    private static final String FILE = "(Ljava/lang/Object;)V";
    private static final String SINGLETONS = "org/springframework/beans/factory/support/DefaultSingletonBeanRegistry";
    private static final String FACTORY_BEANS = "org/springframework/beans/factory/support/FactoryBeanRegistrySupport";
    private static final String BUCKET = "sieve/probe/Bucket";
    private static final Set<String> INVOCATIONS = Set.of("org/springframework/aop/framework/ReflectiveMethodInvocation",
            "org/springframework/web/method/support/InvocableHandlerMethod",
            "org/springframework/web/reactive/result/method/InvocableHandlerMethod");
    private static final Set<String> LISTINGS = Set.of("list", "listFiles", "newDirectoryStream");
    /** File-system provider methods whose first parameter is the path they open, list, or probe. */
    private static final Set<String> FILE_METHODS = Set.of("newByteChannel", "newFileChannel", "newAsynchronousFileChannel",
            "newDirectoryStream", "copy", "checkAccess", "readAttributes", "readAttributesIfExists", "exists",
            "isDirectory", "isRegularFile");
    /** {@code java.io.File} methods that look at the file they are called on. */
    private static final Set<String> SELF_METHODS = Set.of("exists", "isFile", "isDirectory", "length", "list", "listFiles");
    /**
     * {@code java.util.zip.ZipFile} methods that read entries, class bytes and resources of a jar,
     * or list them. Lookups are left out: a class loader probes every earlier jar for a miss.
     */
    private static final Set<String> ZIP_METHODS = Set.of("getInputStream", "entries", "stream");

    private final Set<Path> outputs = new java.util.LinkedHashSet<>();
    private final Path workspace;
    private final Set<String> jdk;
    private final java.util.Map<String, List<Path>> locations = new java.util.concurrent.ConcurrentHashMap<>();
    /** Code-source location to the jar it is, or empty. */
    private final java.util.Map<String, String> jars = new java.util.concurrent.ConcurrentHashMap<>();

    Transformer(List<Path> outputs, Path workspace, Set<String> jdk) {
        // Real paths, so that a symlinked or differently spelled checkout still matches.
        for (Path output : outputs) {
            this.outputs.add(real(output));
        }
        this.workspace = real(workspace);
        this.jdk = Set.copyOf(jdk);
    }

    private static Path real(Path path) {
        try {
            return path.toRealPath();
        } catch (java.io.IOException error) {
            return path.toAbsolutePath().normalize();
        }
    }

    @Override
    public byte[] transform(ClassLoader loader, String name, Class<?> redefined, ProtectionDomain domain, byte[] bytes) {
        if (name == null) {
            return null;
        }
        byte[] hooked;
        try {
            if (name.equals("sieve/probe/ThreadKey")) {
                return Runtime.version().feature() < 19 ? null : threadIds(bytes);
            }
            hooked = jdk.contains(name) ? bytes : frameworkHooks(name, bytes);
        } catch (Throwable error) {
            State.error(name + ": " + error);
            return null;
        }
        byte[] probed = State.evidence() ? probes(name, domain, hooked) : null;
        return probed != null || hooked == bytes ? probed : hooked;
    }

    /** Calls {@code Thread.threadId()}, which the Java 17 this compiles for lacks. */
    static byte[] threadIds(byte[] bytes) {
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        reader.accept(new ClassVisitor(Opcodes.ASM9, writer) {
            @Override
            public MethodVisitor visitMethod(int access, String method, String type, String signature, String[] exceptions) {
                return new MethodVisitor(Opcodes.ASM9, super.visitMethod(access, method, type, signature, exceptions)) {
                    @Override
                    public void visitMethodInsn(int opcode, String owner, String called, String descriptor, boolean isInterface) {
                        if (called.equals("identityHashCode")) {
                            super.visitMethodInsn(Opcodes.INVOKEVIRTUAL, "java/lang/Thread", "threadId", "()J", false);
                            super.visitInsn(Opcodes.L2I);
                        } else {
                            super.visitMethodInsn(opcode, owner, called, descriptor, isInterface);
                        }
                    }
                };
            }
        }, 0);
        return writer.toByteArray();
    }

    private static final String NOTIFIER = "org/junit/runner/notification/RunNotifier";

    /**
     * Adds the calls to {@link Runners} where Surefire and Gradle hand over test classes, and
     * where JUnit 4 and TestNG run them. A method that ends with an exception leaves its class
     * running, and {@link State#flush} then keeps no records.
     */
    private static byte[] frameworkHooks(String name, byte[] bytes) {
        if (name.endsWith("/JUnitPlatformProvider") || name.contains("/junitplatform/JUnitPlatformTest")) {
            Runners.platform = true;
        }
        boolean provider = name.startsWith("org/apache/maven/surefire/") && name.endsWith("Provider");
        boolean handover = name.startsWith("org/apache/maven/surefire/") && name.endsWith("/util/TestsToRun");
        boolean lazy = name.equals("org/apache/maven/surefire/booter/LazyTestsToRun");
        boolean gradle = name.startsWith("org/gradle/api/internal/tasks/testing/SuiteTest");
        boolean builder = name.equals("org/junit/runners/model/RunnerBuilder");
        boolean testng = name.equals("org/testng/TestNG");
        boolean junit = !name.equals("org/junit/internal/builders/IgnoredClassRunner") && mentions(bytes, NOTIFIER);
        boolean node = name.equals("org/junit/platform/engine/support/hierarchical/NodeTestTask");
        if (!node && (Runners.platform || !(provider || handover || lazy || gradle || builder || testng || junit))) {
            return bytes;
        }
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        String descriptor = "Lorg/junit/platform/engine/TestDescriptor;";
        reader.accept(new ClassVisitor(Opcodes.ASM9, writer) {
            private boolean described;

            @Override
            public sieve.agent.asm.FieldVisitor visitField(int access, String field, String type, String signature, Object value) {
                described |= field.equals("testDescriptor") && type.equals(descriptor);
                return super.visitField(access, field, type, signature, value);
            }

            @Override
            public MethodVisitor visitMethod(int access, String method, String type, String signature, String[] exceptions) {
                MethodVisitor next = super.visitMethod(access, method, type, signature, exceptions);
                // Without this hook, overlapping classes share all their evidence.
                if (node && described && method.equals("execute") && type.equals("()V")) {
                    return new Hook(next, code -> {
                        code.visitVarInsn(Opcodes.ALOAD, 0);
                        code.visitVarInsn(Opcodes.ALOAD, 0);
                        code.visitFieldInsn(Opcodes.GETFIELD, name, "testDescriptor", descriptor);
                        call(code, "nodeStarted", "(Ljava/lang/Object;Ljava/lang/Object;)V");
                    }, code -> report(code, 0, "nodeFinished"));
                }
                if ((access & (Opcodes.ACC_STATIC | Opcodes.ACC_ABSTRACT)) != 0) {
                    return next;
                }
                if (handover && method.equals("<init>") && type.equals("(Ljava/util/Set;)V")) {
                    return new Hook(next, code -> {
                        code.visitVarInsn(Opcodes.ALOAD, 1);
                        call(code, "select", "(Ljava/util/Set;)Ljava/util/Set;");
                        code.visitVarInsn(Opcodes.ASTORE, 1);
                    }, code -> { });
                }
                if (lazy && method.equals("iterator") && type.equals("()Ljava/util/Iterator;")) {
                    return new Hook(next, code -> { }, code -> call(code, "remaining", "(Ljava/util/Iterator;)Ljava/util/Iterator;"));
                }
                if (provider && method.equals("invoke") && type.startsWith("(Ljava/lang/Object;)")
                        || gradle && method.equals("stop") && type.equals("()V")) {
                    return new Hook(next, code -> { }, code -> call(code, "flush", "()V"));
                }
                if (gradle && method.startsWith("processTest")) {
                    return new Hook(next, code -> {
                        Label run = new Label();
                        code.visitVarInsn(Opcodes.ALOAD, 1);
                        call(code, "drop", "(Ljava/lang/Object;)Z");
                        code.visitJumpInsn(Opcodes.IFEQ, run);
                        code.visitInsn(Opcodes.RETURN);
                        code.visitLabel(run);
                        code.visitFrame(Opcodes.F_SAME, 0, null, 0, null);
                    }, code -> { });
                }
                if (testng && method.equals("run") && type.equals("()V")) {
                    return new Hook(next, code -> report(code, 0, "testng"), code -> { });
                }
                if (junit && method.startsWith("fireTest") && type.equals("(Lorg/junit/runner/notification/Failure;)V")) {
                    return new Hook(next, code -> report(code, 1, "failure"), code -> { });
                }
                int slot = junit && method.equals("run") && type.equals("(L" + NOTIFIER + ";)V") ? 0
                        : builder && method.equals("safeRunnerForClass") ? 1 : -1;
                return slot < 0 ? next : new Hook(next, code -> report(code, slot, "started"), code -> report(code, slot, "finished"));
            }
        }, 0);
        return writer.toByteArray();
    }

    private static void report(MethodVisitor code, int slot, String hook) {
        code.visitVarInsn(Opcodes.ALOAD, slot);
        call(code, hook, "(Ljava/lang/Object;)V");
    }

    private static void call(MethodVisitor code, String hook, String type) {
        code.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, hook, type, false);
    }

    /** Whether the class file holds {@code text}, as a name in its constant pool would. */
    private static boolean mentions(byte[] bytes, String text) {
        byte[] wanted = text.getBytes(java.nio.charset.StandardCharsets.US_ASCII);
        for (int at = 0; at <= bytes.length - wanted.length; at++) {
            int same = 0;
            while (same < wanted.length && bytes[at + same] == wanted[same]) {
                same++;
            }
            if (same == wanted.length) {
                return true;
            }
        }
        return false;
    }

    /** Inserts code at the start of a method and before each of its normal returns. */
    private static final class Hook extends MethodVisitor {
        private final java.util.function.Consumer<MethodVisitor> before;
        private final java.util.function.Consumer<MethodVisitor> after;

        Hook(MethodVisitor next, java.util.function.Consumer<MethodVisitor> before, java.util.function.Consumer<MethodVisitor> after) {
            super(Opcodes.ASM9, next);
            this.before = before;
            this.after = after;
        }

        @Override
        public void visitCode() {
            super.visitCode();
            before.accept(mv);
        }

        @Override
        public void visitInsn(int opcode) {
            if (opcode >= Opcodes.IRETURN && opcode <= Opcodes.RETURN) {
                after.accept(mv);
            }
            super.visitInsn(opcode);
        }
    }

    private byte[] probes(String name, ProtectionDomain domain, byte[] bytes) {
        boolean creation = name.equals(SINGLETONS) || name.equals(FACTORY_BEANS);
        try {
            if (name.equals("java/util/concurrent/ForkJoinTask")) {
                return taskHooks(bytes);
            }
            if (jdk.contains(name)) {
                return fileProbes(bytes);
            }
            if (creation) {
                bytes = singletonProbes(bytes);
            }
            // Proxies defined into an output directory's domain have no class file there.
            boolean project = false;
            for (Path dir : output(domain)) {
                project |= Files.isRegularFile(dir.resolve(name + ".class"));
            }
            if (project) {
                byte[] probed = methodProbes(name, bytes);
                State.instrumented();
                return probed;
            }
        } catch (Throwable error) {
            State.error(name + ": " + error);
            return null;
        }
        String jar = jar(domain);
        if (jar.isEmpty()) {
            return creation ? bytes : null;
        }
        // A library class: every method callable from outside its jar reports the jar, so that
        // a dependency bump reruns the tests that executed it. One ASM cannot read counts for
        // every test instead of discarding the run's records.
        int id = State.method(Probe.JAR + jar);
        try {
            return libraryProbes(bytes, id);
        } catch (Throwable error) {
            if (INVOCATIONS.contains(name)) {
                State.error(name + ": " + error);
            }
            Probe.always(id);
            return creation ? bytes : null;
        }
    }

    /**
     * The real path of the jar a class was loaded from, or empty. Inside the workspace, that
     * is a class without project output: a proxy, or one a build shaded into its jar.
     */
    private String jar(ProtectionDomain domain) {
        CodeSource source = domain == null ? null : domain.getCodeSource();
        URL location = source == null ? null : source.getLocation();
        if (location == null || !"file".equals(location.getProtocol())) {
            return "";
        }
        return jars.computeIfAbsent(location.toString(), key -> {
            try {
                Path path = real(Path.of(location.toURI()));
                boolean library = path.getFileName().toString().endsWith(".jar") && !path.startsWith(workspace.resolve(".sieve"));
                return library ? path.toString() : "";
            } catch (java.net.URISyntaxException | RuntimeException error) {
                return "";
            }
        });
    }

    /**
     * The output directories a class from this domain may come from: its own, or, for a jar
     * the build packaged inside the workspace (Failsafe tests the packaged jar), all of them.
     */
    private List<Path> output(ProtectionDomain domain) {
        CodeSource source = domain == null ? null : domain.getCodeSource();
        URL location = source == null ? null : source.getLocation();
        if (location == null || !"file".equals(location.getProtocol())) {
            return List.of();
        }
        return locations.computeIfAbsent(location.toString(), key -> {
            try {
                Path path = real(Path.of(location.toURI()));
                if (outputs.contains(path)) {
                    return List.of(path);
                }
                boolean packaged = path.getFileName().toString().endsWith(".jar") && path.startsWith(workspace)
                        && !path.startsWith(workspace.resolve(".sieve"));
                return packaged ? List.copyOf(outputs) : List.of();
            } catch (java.net.URISyntaxException | RuntimeException error) {
                return List.of();
            }
        });
    }

    /**
     * Inserts {@code prologue} at the start of every method it returns a slot or id for. Code
     * is only prepended and leaves the operand stack empty, so existing stack map frames stay
     * valid and nothing is loaded to compute new ones; only the maximum stack is recomputed.
     */
    private static byte[] prepend(byte[] bytes, Prologue prologue) {
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        reader.accept(new ClassVisitor(Opcodes.ASM9, writer) {
            private String owner;

            @Override
            public void visit(int version, int access, String name, String signature, String superName, String[] interfaces) {
                owner = name;
                super.visit(version, access, name, signature, superName, interfaces);
            }

            @Override
            public MethodVisitor visitMethod(int access, String name, String descriptor, String signature, String[] exceptions) {
                MethodVisitor next = super.visitMethod(access, name, descriptor, signature, exceptions);
                return new MethodVisitor(Opcodes.ASM9, next) {
                    @Override
                    public void visitCode() {
                        super.visitCode();
                        prologue.emit(this, owner, access, name, descriptor);
                    }
                };
            }
        }, 0);
        return writer.toByteArray();
    }

    private static byte[] methodProbes(String name, byte[] bytes) {
        return prepend(bytes, (code, owner, access, method, descriptor) -> {
            code.visitLdcInsn(State.method(name + "#" + method + descriptor));
            code.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, "hit", HIT, false);
        });
    }

    /** Wrap singleton creation in a finally block, including beans first requested after refresh. */
    private static byte[] singletonProbes(byte[] bytes) {
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        boolean factory = reader.getClassName().equals(FACTORY_BEANS);
        String method = factory ? "getObjectFromFactoryBean" : "getSingleton";
        boolean[] found = {false};
        reader.accept(new ClassVisitor(Opcodes.ASM9, writer) {
            @Override
            public MethodVisitor visitMethod(int access, String name, String descriptor, String signature, String[] exceptions) {
                MethodVisitor next = super.visitMethod(access, name, descriptor, signature, exceptions);
                if (!name.equals(method) || (access & (Opcodes.ACC_STATIC | Opcodes.ACC_ABSTRACT | Opcodes.ACC_NATIVE)) != 0) {
                    return next;
                }
                // Spring 7.1 adds requiredType before the bean name. The handler needs the exact frame.
                Object[] arguments;
                if (!factory && descriptor.equals("(Ljava/lang/String;Lorg/springframework/beans/factory/ObjectFactory;)Ljava/lang/Object;")) {
                    arguments = new Object[] {SINGLETONS, "java/lang/String", "org/springframework/beans/factory/ObjectFactory"};
                } else if (factory && descriptor.equals("(Lorg/springframework/beans/factory/FactoryBean;Ljava/lang/String;Z)Ljava/lang/Object;")) {
                    arguments = new Object[] {FACTORY_BEANS, "org/springframework/beans/factory/FactoryBean", "java/lang/String", Opcodes.INTEGER};
                } else if (factory && descriptor.equals("(Lorg/springframework/beans/factory/FactoryBean;Ljava/lang/Class;Ljava/lang/String;Z)Ljava/lang/Object;")) {
                    arguments = new Object[] {FACTORY_BEANS, "org/springframework/beans/factory/FactoryBean", "java/lang/Class", "java/lang/String", Opcodes.INTEGER};
                } else {
                    return next;
                }
                int token = arguments.length;
                found[0] = true;
                return new MethodVisitor(Opcodes.ASM9, next) {
                    private final Label start = new Label();
                    private final Label end = new Label();
                    private final Label handler = new Label();

                    @Override
                    public void visitCode() {
                        super.visitCode();
                        super.visitVarInsn(Opcodes.ALOAD, 0);
                        super.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, "singletonStarting", "(Ljava/lang/Object;)L" + BUCKET + ";", false);
                        super.visitVarInsn(Opcodes.ASTORE, token);
                        super.visitLabel(start);
                    }

                    @Override
                    public void visitVarInsn(int opcode, int slot) {
                        super.visitVarInsn(opcode, slot >= token ? slot + 1 : slot);
                    }

                    @Override
                    public void visitIincInsn(int slot, int increment) {
                        super.visitIincInsn(slot >= token ? slot + 1 : slot, increment);
                    }

                    @Override
                    public void visitFrame(int type, int count, Object[] locals, int stackCount, Object[] stack) {
                        Object[] extended = new Object[Math.max(token, count) + 1];
                        java.util.Arrays.fill(extended, Opcodes.TOP);
                        System.arraycopy(locals, 0, extended, 0, Math.min(token, count));
                        extended[token] = BUCKET;
                        if (count > token) {
                            System.arraycopy(locals, token, extended, token + 1, count - token);
                        }
                        super.visitFrame(Opcodes.F_NEW, extended.length, extended, stackCount, stack);
                    }

                    @Override
                    public void visitLocalVariable(String name, String descriptor, String signature, Label start, Label end, int slot) {
                        super.visitLocalVariable(name, descriptor, signature, start, end, slot >= token ? slot + 1 : slot);
                    }

                    @Override
                    public AnnotationVisitor visitLocalVariableAnnotation(int type, TypePath path, Label[] start, Label[] end, int[] slots, String descriptor, boolean visible) {
                        int[] extended = slots.clone();
                        for (int i = 0; i < extended.length; i++) {
                            if (extended[i] >= token) extended[i]++;
                        }
                        return super.visitLocalVariableAnnotation(type, path, start, end, extended, descriptor, visible);
                    }

                    private void restore() {
                        super.visitVarInsn(Opcodes.ALOAD, token);
                        super.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, "singletonFinished", "(L" + BUCKET + ";)V", false);
                    }

                    @Override
                    public void visitInsn(int opcode) {
                        if (opcode == Opcodes.ARETURN) restore();
                        super.visitInsn(opcode);
                    }

                    @Override
                    public void visitMaxs(int stack, int locals) {
                        super.visitLabel(end);
                        super.visitTryCatchBlock(start, end, handler, null);
                        super.visitLabel(handler);
                        Object[] frame = java.util.Arrays.copyOf(arguments, token + 1);
                        frame[token] = BUCKET;
                        super.visitFrame(Opcodes.F_NEW, frame.length, frame, 1, new Object[] {"java/lang/Throwable"});
                        restore();
                        super.visitInsn(Opcodes.ATHROW);
                        super.visitMaxs(Math.max(2, stack), locals + 1);
                    }
                };
            }
        }, ClassReader.EXPAND_FRAMES);
        if (!found[0]) throw new IllegalStateException("Spring singleton creation hook unavailable");
        return writer.toByteArray();
    }

    /** Private methods are only called from their own class, whose other methods report already. */
    private static byte[] libraryProbes(byte[] bytes, int id) {
        boolean[] found = {false};
        byte[] probed = prepend(bytes, (code, owner, access, method, descriptor) -> {
            boolean advised = owner.equals("org/springframework/aop/framework/ReflectiveMethodInvocation") && method.equals("proceed");
            boolean handler = (owner.equals("org/springframework/web/method/support/InvocableHandlerMethod") && method.equals("invokeForRequest"))
                    || (owner.equals("org/springframework/web/reactive/result/method/InvocableHandlerMethod") && method.equals("invoke"));
            if ((advised || handler) && (access & Opcodes.ACC_STATIC) == 0) {
                found[0] = true;
                code.visitVarInsn(Opcodes.ALOAD, 0);
                code.visitMethodInsn(Opcodes.INVOKEVIRTUAL, owner, advised ? "getMethod" : "getBridgedMethod", "()Ljava/lang/reflect/Method;", false);
                code.visitVarInsn(Opcodes.ALOAD, 0);
                code.visitMethodInsn(Opcodes.INVOKEVIRTUAL, owner, advised ? "getThis" : "getBean", "()Ljava/lang/Object;", false);
                code.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, "invocation", "(Ljava/lang/reflect/Method;Ljava/lang/Object;)V", false);
            }
            if ((access & Opcodes.ACC_PRIVATE) == 0) {
                code.visitLdcInsn(id);
                code.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, "library", HIT, false);
            }
        });
        if (INVOCATIONS.contains(new ClassReader(bytes).getClassName()) && !found[0]) {
            throw new IllegalStateException("Spring method invocation hook unavailable");
        }
        return probed;
    }

    /**
     * Reports the {@code File}, {@code String}, or {@code Path} that a method opens, lists, or
     * probes: the first parameter, or the {@code File} or {@code ZipFile} itself.
     */
    /** Brackets the one method that runs a fork/join task; it catches what the task throws. */
    private static byte[] taskHooks(byte[] bytes) {
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        reader.accept(new ClassVisitor(Opcodes.ASM9, writer) {
            @Override
            public MethodVisitor visitMethod(int access, String method, String type, String signature, String[] exceptions) {
                MethodVisitor next = super.visitMethod(access, method, type, signature, exceptions);
                if (!method.equals("doExec") || !type.startsWith("()")) {
                    return next;
                }
                Probe.tasks = true;
                return new Hook(next, code -> call(code, "taskStarted", "()V"), code -> call(code, "taskFinished", "()V"));
            }
        }, 0);
        return writer.toByteArray();
    }

    private static byte[] fileProbes(byte[] bytes) {
        return prepend(bytes, (code, owner, access, method, descriptor) -> {
            int slot = slot(owner, access, method, descriptor);
            if (slot >= 0) {
                String probe = owner.equals(ZIP) ? "jar" : LISTINGS.contains(method) ? "list" : "file";
                code.visitVarInsn(Opcodes.ALOAD, slot);
                code.visitMethodInsn(Opcodes.INVOKESTATIC, PROBE, probe, FILE, false);
            }
        });
    }

    private static final String ZIP = "java/util/zip/ZipFile";

    /** The local variable slot holding the file a method uses, or -1. */
    private static int slot(String owner, int access, String name, String type) {
        if ((access & Opcodes.ACC_STATIC) != 0) {
            return -1;
        }
        if (owner.equals("java/io/File")) {
            return SELF_METHODS.contains(name) ? 0 : -1;
        }
        if (owner.equals(ZIP)) {
            return ZIP_METHODS.contains(name) ? 0 : -1;
        }
        if (name.equals("<init>")) {
            return type.startsWith("(Ljava/io/File;") ? 1 : -1;
        }
        return FILE_METHODS.contains(name) && type.startsWith("(Ljava/nio/file/Path;") ? 1 : -1;
    }

    /** Code to insert at the start of a method with code. */
    private interface Prologue {
        void emit(MethodVisitor code, String owner, int access, String method, String descriptor);
    }
}
