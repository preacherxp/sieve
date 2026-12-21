package org.junit.platform.engine;

public interface ConfigurationParameters {
    java.util.Optional<String> get(String key);
    java.util.Optional<Boolean> getBoolean(String key);
}
