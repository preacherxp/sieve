package org.junit.platform.engine;

public interface TestDescriptor {
    UniqueId getUniqueId();
    java.util.Optional<TestSource> getSource();
    java.util.Optional<TestDescriptor> getParent();
}
